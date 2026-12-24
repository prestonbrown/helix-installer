// SPDX-License-Identifier: GPL-3.0-or-later

//! The HelixScreen release lists and GitHub's release assets: which release a step installs,
//! and where its files come from with the hash each is checked against.

use super::StepOutcome;
use crate::keys::ReleaseKeys;
use crate::manifest::{Artifact, Channel};
use crate::manifest_sig::{verify_channel_signatures, ChannelSigError, ListSignatures};
use crate::transport::{Env, TransportError};
use crate::version::ReleaseVersion;
use serde::Deserialize;
use std::collections::BTreeMap;

const RELEASES_BASE: &str = "https://releases.helixscreen.org";

/// The release list of `channel`: `assets.<platform>` = `{url, sha256, size}` plus the `tag`.
pub fn releases_manifest_url(channel: Channel) -> String {
    format!("{RELEASES_BASE}/{}/manifest.json", channel.as_str())
}

/// Assets the release list does not carry are published only on GitHub; `/<tag>` follows.
pub const GITHUB_RELEASE_API: &str =
    "https://api.github.com/repos/prestonbrown/helixscreen/releases/tags";

#[derive(Deserialize)]
pub(crate) struct ReleaseManifest {
    #[serde(default)]
    version: Option<String>,
    pub(crate) tag: String,
    pub(crate) assets: BTreeMap<String, ReleaseAsset>,
    /// The release's `install.sh`, when the list names one.
    #[serde(default)]
    installer: Option<ReleaseAsset>,
}

impl ReleaseManifest {
    /// The release's version, from `version` or else its tag.
    fn release_version(&self) -> Result<ReleaseVersion, StepOutcome> {
        let text = self.version.as_deref().unwrap_or(&self.tag);
        ReleaseVersion::parse(text).ok_or_else(|| {
            StepOutcome::failed(format!(
                "the release list names an unreadable version: {text}"
            ))
        })
    }
}

#[derive(Deserialize)]
pub(crate) struct ReleaseAsset {
    pub(crate) url: String,
    pub(crate) sha256: String,
    #[serde(default)]
    pub(crate) size: Option<u64>,
}

impl ReleaseAsset {
    /// The file name the URL ends in.
    pub(crate) fn file_name(&self) -> &str {
        self.url.rsplit('/').next().unwrap_or_default()
    }

    /// The download, named `name`.
    pub(crate) fn artifact(&self, name: &str) -> Artifact {
        Artifact {
            url: self.url.clone(),
            sha256: self.sha256.clone(),
            filename: Some(name.into()),
        }
    }
}

#[derive(Deserialize)]
struct GithubRelease {
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

/// A name from a network response that becomes a file name: one plain name.
pub(crate) fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
}

/// The channels an update reads: the pin, if any; else, for an installed prerelease, beta and
/// stable (the newest wins, so a beta tester reaches the stable release once it is out); else
/// stable alone.
pub(crate) fn update_channels(pinned: Option<Channel>, installed: &ReleaseVersion) -> Vec<Channel> {
    match pinned {
        Some(c) => vec![c],
        None if installed.is_prerelease() => vec![Channel::Beta, Channel::Stable],
        None => vec![Channel::Stable],
    }
}

/// The first stable release a new install takes. Until it is the stable release, new installs
/// take the beta: the stable releases before it ship an `install.sh` this installer cannot drive.
/// The decision reads whatever the stable list names, so a patch release published to the stable
/// list from an older series (a 1.0.x after 1.1.0) sends new installs back to the beta.
const FIRST_STABLE_FOR_NEW_INSTALLS: &str = "1.1.0";

/// The channel a new install (or a removal, which has no installed version to follow) reads
/// when nothing pins one, given the newest stable release.
pub fn new_install_channel(stable: &ReleaseVersion) -> Channel {
    match ReleaseVersion::parse(FIRST_STABLE_FOR_NEW_INSTALLS) {
        Some(first) if *stable >= first => Channel::Stable,
        _ => Channel::Beta,
    }
}

/// The channels a new install or a removal reads: the pin, if any, else `new_install_channel`
/// of the stable release list as it is now.
pub(crate) async fn new_install_channels(
    env: &Env,
    release_keys: &ReleaseKeys,
    pinned: Option<Channel>,
) -> Result<Vec<Channel>, StepOutcome> {
    if let Some(c) = pinned {
        return Ok(vec![c]);
    }
    let (_, stable) = newest(env, release_keys, &[Channel::Stable]).await?;
    Ok(vec![new_install_channel(&stable)])
}

/// What a run that found nothing newer to install says on its finish screen. A development build
/// can be newer than every release.
pub(crate) fn up_to_date_note(
    installed: &ReleaseVersion,
    channels: &[Channel],
    offered: &ReleaseVersion,
) -> String {
    let channels = channels
        .iter()
        .map(|c| c.as_str())
        .collect::<Vec<_>>()
        .join(" or ");
    if installed > offered {
        return format!(
            "a newer build of HelixScreen is installed ({installed}) than the newest {channels} \
             release ({offered})"
        );
    }
    format!("{installed} is installed, and the newest {channels} release is {offered}")
}

/// The guide to updating HelixScreen without this installer.
pub const UPGRADING_GUIDE: &str = "https://helixscreen.org/upgrading/";

/// The installer drives `install.sh` and the K-Touch release zips as 1.1 ships them, so an
/// older release is refused before anything is downloaded or sent to the printer.
pub(crate) fn require_supported(offered: &ReleaseVersion) -> Result<(), StepOutcome> {
    if offered.series_at_least(1, 1) {
        return Ok(());
    }
    Err(StepOutcome::Refused {
        doc: UPGRADING_GUIDE.into(),
        reason: format!(
            "The easy installer supports HelixScreen 1.1 and newer, and the newest release it \
             would install here is {offered}. Update HelixScreen the usual way for now; the \
             guide shows how."
        ),
    })
}

/// Whether an update of `installed` installs `offered`: only a newer release. A run and the
/// printer list both decide with this.
pub fn offers_update(installed: &ReleaseVersion, offered: &ReleaseVersion) -> bool {
    offered > installed
}

/// The newest of `releases`, the first winning a tie.
fn newest_of<T>(
    releases: impl IntoIterator<Item = (T, ReleaseVersion)>,
) -> Option<(T, ReleaseVersion)> {
    let mut newest: Option<(T, ReleaseVersion)> = None;
    for (release, version) in releases {
        if newest.as_ref().is_none_or(|(_, best)| version > *best) {
            newest = Some((release, version));
        }
    }
    newest
}

/// The newest release of `channels`, the first winning a tie. Each list is read only once its
/// signatures all verify against `release_keys`.
pub(crate) async fn newest(
    env: &Env,
    release_keys: &ReleaseKeys,
    channels: &[Channel],
) -> Result<(ReleaseManifest, ReleaseVersion), StepOutcome> {
    let mut read = Vec::with_capacity(channels.len());
    for &channel in channels {
        let list_url = releases_manifest_url(channel);
        let release = fetch_signed_release_list(env, release_keys, channel, &list_url).await?;
        let version = release.release_version()?;
        read.push((release, version));
    }
    newest_of(read).ok_or_else(|| StepOutcome::failed("no release channel to read"))
}

/// The release each of `channels` offers now, each list read and verified as a run reads it. A
/// channel whose list cannot be read or verified is left out.
pub async fn channel_releases(
    env: &Env,
    release_keys: &ReleaseKeys,
    channels: &[Channel],
) -> Vec<(Channel, ReleaseVersion)> {
    let mut read = Vec::with_capacity(channels.len());
    for &channel in channels {
        if let Ok((_, version)) = newest(env, release_keys, &[channel]).await {
            read.push((channel, version));
        }
    }
    read
}

/// The release an update of `installed` would take, from lists `channel_releases` already
/// read: the newest of the channels the update reads. `None` when one of those lists is missing.
pub fn update_offer(
    pinned: Option<Channel>,
    installed: &ReleaseVersion,
    read: &[(Channel, ReleaseVersion)],
) -> Option<ReleaseVersion> {
    let versions = update_channels(pinned, installed)
        .into_iter()
        .map(|c| {
            read.iter()
                .find(|(r, _)| *r == c)
                .map(|(_, v)| ((), v.clone()))
        })
        .collect::<Option<Vec<_>>>()?;
    newest_of(versions).map(|(_, v)| v)
}

/// Largest release list, `.minisig` and `.pqsig` read, the limits HelixScreen's own updater
/// holds them to: a list is a few tens of KB, a `.minisig` 300 bytes and a `.pqsig` 29 KB.
const MAX_LIST_BYTES: usize = 4 << 20;
const MAX_MINISIG_BYTES: usize = 1024;
const MAX_PQSIG_BYTES: usize = 64 * 1024;

/// One signature file of the release list `what`, at `url`.
async fn fetch_signature(
    env: &Env,
    what: &str,
    kind: &str,
    url: &str,
    max: usize,
) -> Result<String, StepOutcome> {
    let text = env.fetch.get_bytes(url, max).await.and_then(|b| {
        String::from_utf8(b).map_err(|_| TransportError::Protocol("not a text file".into()))
    });
    text.map_err(|e| {
        StepOutcome::failed(format!(
            "{what} has no {kind} ({url}: {e}). The installer installs only a release whose list \
             carries all of HelixScreen's release signatures, so nothing was installed."
        ))
    })
}

/// The release list at `list_url`, parsed only after its signatures at `<list_url>.minisig` and
/// `<list_url>.pqsig` all verify over the exact bytes fetched; a missing or failing one stops the
/// step before any hash in the list is used.
async fn fetch_signed_release_list(
    env: &Env,
    keys: &ReleaseKeys,
    channel: Channel,
    list_url: &str,
) -> Result<ReleaseManifest, StepOutcome> {
    let what = format!("the {} release list", channel.as_str());
    let list = env
        .fetch
        .get_bytes(list_url, MAX_LIST_BYTES)
        .await
        .map_err(|e| StepOutcome::failed(format!("could not fetch {what}: {e}")))?;
    let sig_url = format!("{list_url}.minisig");
    let minisig = fetch_signature(env, &what, "signature", &sig_url, MAX_MINISIG_BYTES).await?;
    let pq_url = format!("{list_url}.pqsig");
    let pqsig = fetch_signature(
        env,
        &what,
        "post-quantum signature",
        &pq_url,
        MAX_PQSIG_BYTES,
    )
    .await?;
    let sigs = ListSignatures {
        minisig: &minisig,
        pqsig: &pqsig,
    };
    verify_channel_signatures(&list, sigs, channel.as_str(), keys).map_err(|e| {
        StepOutcome::failed(match e {
            ChannelSigError::BadSignature => format!(
                "{what} is not signed with HelixScreen's release key: its signature ({sig_url}) \
                 does not match it, so its file hashes cannot be trusted and nothing was installed."
            ),
            ChannelSigError::PostQuantum(e) => format!(
                "{what} failed its post-quantum signature check ({pq_url}): {e}. Its file hashes \
                 cannot be trusted, so nothing was installed."
            ),
            ChannelSigError::WrongChannel { expected, found } => format!(
                "{what} was signed for another channel: its signature ({sig_url}) has trusted \
                 comment {found:?}, expected {expected:?}. Nothing was installed."
            ),
        })
    })?;
    serde_json::from_slice(&list)
        .map_err(|e| StepOutcome::failed(format!("{what} is unreadable: {e}")))
}

/// Takes the `Env` rather than the `StepCtx`: a shared borrow of the context held across an
/// await would make the runner's future not `Send`.
pub(crate) async fn fetch_json<T: for<'de> Deserialize<'de>>(
    env: &Env,
    url: &str,
    what: &str,
) -> Result<T, StepOutcome> {
    let text = env
        .fetch
        .get_text(url)
        .await
        .map_err(|e| StepOutcome::failed(format!("could not fetch {what}: {e}")))?;
    serde_json::from_str(&text)
        .map_err(|e| StepOutcome::failed(format!("{what} is unreadable: {e}")))
}

/// `github_asset`, answered from the session's earlier lookups when it has one.
pub(crate) async fn github_asset_cached(
    ctx: &mut super::StepCtx<'_>,
    tag: &str,
    name: &str,
) -> Result<Artifact, StepOutcome> {
    let key = (tag.to_string(), name.to_string());
    if let Some(a) = ctx.session.github_assets.get(&key) {
        return Ok(a.clone());
    }
    let env = ctx.env;
    let asset = github_asset(env, tag, name).await?;
    ctx.session.github_assets.insert(key, asset.clone());
    Ok(asset)
}

/// The release list's entry for the file `name`, found by the file name its URL ends in so
/// the lookup does not depend on the key the list files it under. A release published before
/// the list carried this file has no entry; the caller falls back to GitHub.
pub(crate) fn listed_asset(release: &ReleaseManifest, name: &str) -> Option<Artifact> {
    release
        .assets
        .values()
        .find(|a| a.file_name() == name)
        .map(|a| a.artifact(name))
}

/// Where a release's `install.sh` hash comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScriptSource {
    /// The `installer` entry of the signed release list, with the size in bytes it gives, if any.
    SignedList { size: Option<u64> },
    /// GitHub's digest of the release asset.
    Github,
}

/// The release's `install.sh` and the source of its hash. The list's `installer` entry decides
/// alone, so writing to GitHub's releases cannot change the script the printer runs; a list
/// without the entry leaves the hash to GitHub's digest.
pub(crate) async fn installer_script(
    ctx: &mut super::StepCtx<'_>,
    release: &ReleaseManifest,
) -> Result<(Artifact, ScriptSource), StepOutcome> {
    if let Some(entry) = &release.installer {
        return Ok((
            entry.artifact("install.sh"),
            ScriptSource::SignedList { size: entry.size },
        ));
    }
    ctx.log(format!(
        "the release list for {} names no install.sh, so it is checked against GitHub's digest",
        release.tag
    ));
    let script = github_asset_cached(ctx, &release.tag, "install.sh").await?;
    Ok((script, ScriptSource::Github))
}

/// The asset `name` of the GitHub release `tag`, checked against the asset's `digest`.
pub(crate) async fn github_asset(
    env: &Env,
    tag: &str,
    name: &str,
) -> Result<Artifact, StepOutcome> {
    if !safe_name(tag) {
        return Err(StepOutcome::failed(format!(
            "the release list names an unusable tag: {tag}"
        )));
    }
    let url = format!("{GITHUB_RELEASE_API}/{tag}");
    let release: GithubRelease = fetch_json(env, &url, "the GitHub release").await?;
    let Some(asset) = release.assets.into_iter().find(|a| a.name == name) else {
        return Err(StepOutcome::failed(format!(
            "the GitHub release {tag} has no {name}"
        )));
    };
    let Some(sha256) = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
    else {
        return Err(StepOutcome::failed(format!(
            "{name} in the GitHub release {tag} has no sha256 digest"
        )));
    };
    Ok(Artifact {
        url: asset.browser_download_url,
        sha256: sha256.to_string(),
        filename: Some(name.into()),
    })
}
