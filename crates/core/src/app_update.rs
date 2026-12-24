// SPDX-License-Identifier: GPL-3.0-or-later

//! The installer's own updates: the three signatures a downloaded app bundle needs before it may
//! replace the running copy. They are made with the printer list's keys under a context string
//! and a trusted comment of their own, so no list's signatures pass for a bundle's, nor the
//! reverse. The comment names the version and the bundle, which the update manifest
//! (`latest.json`, unsigned) only claims.

use crate::keys::ListKeys;
use crate::manifest_sig::{verify_joined, SignatureError};
use crate::pq_sig::APP_UPDATE_CONTEXT;
use crate::version::ReleaseVersion;

/// A bundle the release workflow publishes for the in-app updater.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppBundle {
    LinuxX64AppImage,
    LinuxArm64AppImage,
    WindowsX64Setup,
    /// One archive for both Mac architectures.
    MacUniversalApp,
}

impl AppBundle {
    pub const ALL: [AppBundle; 4] = [
        AppBundle::LinuxX64AppImage,
        AppBundle::LinuxArm64AppImage,
        AppBundle::WindowsX64Setup,
        AppBundle::MacUniversalApp,
    ];

    /// The platform it is signed for.
    pub fn target(self) -> &'static str {
        match self {
            AppBundle::LinuxX64AppImage => "linux-x86_64",
            AppBundle::LinuxArm64AppImage => "linux-aarch64",
            AppBundle::WindowsX64Setup => "windows-x86_64",
            AppBundle::MacUniversalApp => "darwin-universal",
        }
    }

    /// The kind of package it is, by the updater's name for it.
    pub fn kind(self) -> &'static str {
        match self {
            AppBundle::LinuxX64AppImage | AppBundle::LinuxArm64AppImage => "appimage",
            AppBundle::WindowsX64Setup => "nsis",
            AppBundle::MacUniversalApp => "app",
        }
    }

    pub fn parse(target: &str, kind: &str) -> Option<AppBundle> {
        Self::ALL
            .into_iter()
            .find(|b| b.target() == target && b.kind() == kind)
    }

    /// The bundle that replaces a copy running on `os` and `arch` (`std::env::consts`) that was
    /// installed from a `package` of that kind; `None` when none is published for it. A copy that
    /// does not know its package takes the platform's one bundle, as the updater plugin does.
    pub fn for_copy(os: &str, arch: &str, package: Option<&str>) -> Option<AppBundle> {
        let bundle = match (os, arch) {
            ("linux", "x86_64") => AppBundle::LinuxX64AppImage,
            ("linux", "aarch64") => AppBundle::LinuxArm64AppImage,
            ("windows", "x86_64") => AppBundle::WindowsX64Setup,
            ("macos", _) => AppBundle::MacUniversalApp,
            _ => return None,
        };
        package
            .is_none_or(|kind| kind == bundle.kind())
            .then_some(bundle)
    }

    /// The trusted comment it is signed with as `version` at `signed_at` (Unix seconds).
    fn trusted_comment(self, version: &str, signed_at: u64) -> String {
        format!(
            "file:installer/app version:{version} target:{} kind:{} signed:{signed_at}",
            self.target(),
            self.kind()
        )
    }

    /// When it was signed, from a trusted comment that is exactly this bundle's at `version`.
    fn signed_at(self, version: &str, comment: &str) -> Option<u64> {
        let at = comment.rsplit_once(':')?.1.parse().ok()?;
        (comment == self.trusted_comment(version, at)).then_some(at)
    }
}

/// Why a downloaded update was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AppSigError {
    #[error(transparent)]
    Signature(#[from] SignatureError),
    #[error("it was signed as {found:?}, not as version {version} for {target} ({kind})")]
    WrongBundle {
        version: String,
        target: &'static str,
        kind: &'static str,
        found: String,
    },
    #[error("version {offered} is not newer than this one ({running})")]
    NotNewer { offered: String, running: String },
}

/// An app bundle whose signatures were checked. Only `verify_app_update` makes one, and it holds
/// the very bytes that were checked.
#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedApp {
    bytes: Vec<u8>,
    signed_at: u64,
}

impl VerifiedApp {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// When it was signed (Unix seconds).
    pub fn signed_at(&self) -> u64 {
        self.signed_at
    }
}

/// Accepts `bytes` as the update to version `offered` of a `running` copy only when all three
/// signatures in `sig` verify by `keys`, their trusted comment names exactly `offered` and
/// `bundle`, and `offered` is newer than `running`. `sig` is laid out as a printer list's
/// signatures file.
pub fn verify_app_update(
    bytes: Vec<u8>,
    sig: &str,
    offered: &str,
    bundle: AppBundle,
    running: &str,
    keys: &ListKeys,
) -> Result<VerifiedApp, AppSigError> {
    let found = verify_joined(&bytes, sig, APP_UPDATE_CONTEXT, keys)?;
    let Some(signed_at) = bundle.signed_at(offered, &found) else {
        return Err(AppSigError::WrongBundle {
            version: offered.to_string(),
            target: bundle.target(),
            kind: bundle.kind(),
            found,
        });
    };
    let newer = match (
        ReleaseVersion::parse(offered),
        ReleaseVersion::parse(running),
    ) {
        (Some(offered), Some(running)) => offered > running,
        _ => false,
    };
    if !newer {
        return Err(AppSigError::NotNewer {
            offered: offered.to_string(),
            running: running.to_string(),
        });
    }
    Ok(VerifiedApp { bytes, signed_at })
}
