// SPDX-License-Identifier: GPL-3.0-or-later

//! The HelixScreen release lists: which release a step installs, and where its files come from
//! with the hash each is checked against. Every such hash comes from a signed list, directly or
//! through a file the list hashes.

use super::StepOutcome;
use crate::keys::ReleaseKeys;
use crate::manifest::{Artifact, Channel};
use crate::manifest_sig::{verify_channel_signatures, ChannelSigError, ListSignatures};
use crate::transport::{Env, TransportError};
use crate::version::ReleaseVersion;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const RELEASES_BASE: &str = "https://releases.helixscreen.org";

/// The release list of `channel`: `assets.<platform>` = `{url, sha256, size}` plus the `tag`.
pub fn releases_manifest_url(channel: Channel) -> String {
    format!("{RELEASES_BASE}/{}/manifest.json", channel.as_str())
}

#[derive(Deserialize)]
pub(crate) struct ReleaseManifest {
    #[serde(default)]
    version: Option<String>,
    pub(crate) tag: String,
    pub(crate) assets: BTreeMap<String, ReleaseAsset>,
    /// The release's `install.sh`, when the list names one.
    #[serde(default)]
    pub(crate) installer: Option<ReleaseAsset>,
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

/// The release list's entry for the file `name`, found by the file name its URL ends in so
/// the lookup does not depend on the key the list files it under. The size is the list's, if it
/// gives one.
pub(crate) fn listed_asset(
    release: &ReleaseManifest,
    name: &str,
) -> Option<(Artifact, Option<u64>)> {
    release
        .assets
        .values()
        .find(|a| a.file_name() == name)
        .map(|a| (a.artifact(name), a.size))
}

/// Largest `install.sh` taken out of a release archive; it is under 1 MiB.
pub(crate) const MAX_SCRIPT_BYTES: u64 = 8 << 20;

/// The `install.sh` at the top of the release archive (a zip) at `path`, which the caller has
/// checked against the signed list's hash. Only the entry of exactly that name is read, so no
/// name in the archive is ever used as a path, and it must be one plain file under its own name.
pub(crate) fn install_sh_in_archive(path: &Path) -> Result<Vec<u8>, String> {
    const NAME: &str = "install.sh";
    let unreadable = |e: &dyn std::fmt::Display| format!("it is not a readable zip: {e}");
    let file = std::fs::File::open(path).map_err(|e| unreadable(&e))?;
    let zip = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| unreadable(&e))?;
    let directory = zip.central_directory_start();
    let mut reader = zip.into_inner();
    // The zip reader keeps one entry per name, so they are counted in the directory itself.
    match entries_named(&mut reader, directory, NAME.as_bytes()).map_err(|e| unreadable(&e))? {
        0 => return Err(format!("it holds no {NAME}")),
        1 => {}
        _ => return Err(format!("it holds more than one {NAME}")),
    }
    let mut zip = zip::ZipArchive::new(reader).map_err(|e| unreadable(&e))?;
    let entry = zip
        .by_name(NAME)
        .map_err(|_| format!("it holds no {NAME}"))?;
    // The zip reader goes by the name in this field when there is one, so an entry the count
    // above saw under another name can be the one read here.
    if has_extra_field(entry.extra_data().unwrap_or_default(), UNICODE_PATH) {
        return Err(format!("its {NAME} is given a second name"));
    }
    if !entry.is_file() {
        return Err(format!("its {NAME} is a link or a folder, not a file"));
    }
    let mut script = Vec::new();
    entry
        .take(MAX_SCRIPT_BYTES + 1)
        .read_to_end(&mut script)
        .map_err(|e| unreadable(&e))?;
    if script.len() as u64 > MAX_SCRIPT_BYTES {
        return Err(format!("its {NAME} is larger than any installer"));
    }
    Ok(script)
}

/// The Info-ZIP Unicode Path extra field, which replaces an entry's name.
const UNICODE_PATH: u16 = 0x7075;

/// Whether a zip entry's extra data holds a field with this id.
fn has_extra_field(mut data: &[u8], id: u16) -> bool {
    while let [id0, id1, len0, len1, rest @ ..] = data {
        if u16::from_le_bytes([*id0, *id1]) == id {
            return true;
        }
        let len = usize::from(u16::from_le_bytes([*len0, *len1]));
        data = rest.get(len..).unwrap_or_default();
    }
    false
}

/// How many records of the zip central directory starting at `at` are named `name`.
fn entries_named(r: &mut (impl Read + Seek), at: u64, name: &[u8]) -> std::io::Result<usize> {
    r.seek(SeekFrom::Start(at))?;
    let mut found = 0;
    loop {
        let mut head = [0u8; 46];
        if r.read_exact(&mut head).is_err() || head[..4] != *b"PK\x01\x02" {
            return Ok(found);
        }
        let len = |i: usize| u16::from_le_bytes([head[i], head[i + 1]]);
        let mut entry = vec![0; usize::from(len(28))];
        r.read_exact(&mut entry)?;
        if entry == name {
            found += 1;
        }
        r.seek(SeekFrom::Current(i64::from(len(30)) + i64::from(len(32))))?;
    }
}
