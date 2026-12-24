// SPDX-License-Identifier: GPL-3.0-or-later

//! `manifest-lint <manifest.json> <asset_root> [--allow-unverified | --signing]`: checks an
//! unsigned manifest; `--signing` also refuses a recipe still awaiting its hardware run.
//! `manifest-lint --digests <manifest.json>`: prints each recipe's id and the behavior digest a
//! verified run records for it.
//! `manifest-lint --verify-list <file> [--pubkey <file> --pq-pubkey <file>]`: checks a signed
//! `manifest.json` or `printer_database.json` the way the app does, with the signatures beside it
//! and the compiled-in printer list keys, or the given throwaway ones.
//! `manifest-lint --check-keys`: fails unless the compiled-in printer list keys are complete and
//! none is a release key.
//! `manifest-lint --verify-release <stable|beta|dev> <list.json>`: checks a HelixScreen release
//! list the way the app does, with the `.minisig` and `.pqsig` beside it and the compiled-in keys.

use helix_installer_core::keys::{ListKeys, PRINTER_LIST_KEYS, RELEASE_KEYS};
use helix_installer_core::lint::{behavior_sha256, lint_for_signing, lint_with};
use helix_installer_core::manifest::Manifest;
use helix_installer_core::manifest_sig::{
    list_keys_problem, signatures_location, verify_channel_signatures, verify_list_signatures,
    ListSignatures, SignedList,
};
use std::path::Path;
use std::process::ExitCode;

fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{path}: {e}"))
}

fn read_text(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))
}

/// Value following `flag` in `args`, if any.
fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let at = args.iter().position(|a| a == flag)?;
    args.get(at + 1).map(String::as_str)
}

fn verify_list_mode(args: &[String]) -> ExitCode {
    let keys = match args {
        [_, _] => Ok(PRINTER_LIST_KEYS.clone()),
        [_, _, p, minisign, q, pq] if p == "--pubkey" && q == "--pq-pubkey" => read_text(minisign)
            .and_then(|minisign| {
                Ok(ListKeys {
                    minisign: minisign.into(),
                    pq: read_text(pq)?.into(),
                })
            }),
        _ => Err(
            "usage: manifest-lint --verify-list <file> [--pubkey <file> --pq-pubkey <file>]"
                .to_string(),
        ),
    };
    let checked = keys.and_then(|keys| {
        let path = &args[1];
        let name = Path::new(path).file_name().unwrap_or_default();
        let list = SignedList::ALL
            .into_iter()
            .find(|l| name == l.file_name())
            .ok_or_else(|| format!("{path}: not a file the printer list keys sign"))?;
        let bytes = read(path)?;
        let sig = read_text(&signatures_location(path, &bytes))?;
        Ok((path, verify_list_signatures(&bytes, &sig, list, &keys)))
    });
    match checked {
        Ok((path, Ok(signed_at))) => {
            println!("{path}: all three signatures verify, signed at {signed_at}");
            ExitCode::SUCCESS
        }
        Ok((path, Err(e))) => {
            eprintln!("{path}: refused: {e}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}

fn check_keys_mode() -> ExitCode {
    match list_keys_problem(&PRINTER_LIST_KEYS, &RELEASE_KEYS) {
        None => {
            println!("the printer list keys are complete");
            ExitCode::SUCCESS
        }
        Some(problem) => {
            eprintln!("crates/core/src/keys/printer-list*.pub: {problem} (docs/SIGNING.md)");
            ExitCode::FAILURE
        }
    }
}

fn verify_release_mode(args: &[String]) -> ExitCode {
    let [_, channel, list_path] = args else {
        eprintln!("usage: manifest-lint --verify-release <stable|beta|dev> <list.json>");
        return ExitCode::from(2);
    };
    let files = read(list_path).and_then(|list| {
        let minisig = read_text(&format!("{list_path}.minisig"))?;
        Ok((list, minisig, read_text(&format!("{list_path}.pqsig"))?))
    });
    let (list, minisig, pqsig) = match files {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let sigs = ListSignatures {
        minisig: &minisig,
        pqsig: &pqsig,
    };
    match verify_channel_signatures(&list, sigs, channel, &RELEASE_KEYS) {
        Ok(()) => {
            println!("{list_path}: all three signatures verify for {channel}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{list_path}: refused: {e:?}");
            ExitCode::FAILURE
        }
    }
}

fn read_manifest(path: &str) -> Result<Manifest, ExitCode> {
    let bytes = std::fs::read(path).map_err(|e| {
        eprintln!("{path}: {e}");
        ExitCode::from(2)
    })?;
    serde_json::from_slice(&bytes).map_err(|e| {
        eprintln!("{path}: {e}");
        ExitCode::from(2)
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--verify-list") {
        return verify_list_mode(&args);
    }
    if args.first().is_some_and(|a| a == "--check-keys") {
        return check_keys_mode();
    }
    if args.first().is_some_and(|a| a == "--verify-release") {
        return verify_release_mode(&args);
    }
    if let Some(path) = flag_value(&args, "--digests") {
        return match read_manifest(path) {
            Ok(m) => {
                for (id, steps) in &m.recipes {
                    println!("{id} {}", behavior_sha256(steps));
                }
                ExitCode::SUCCESS
            }
            Err(c) => c,
        };
    }
    let mut allow_unverified = false;
    let mut signing = false;
    let mut paths = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--allow-unverified" => allow_unverified = true,
            "--signing" => signing = true,
            _ => paths.push(arg),
        }
    }
    let ([manifest_path, asset_root], false) = (paths.as_slice(), allow_unverified && signing)
    else {
        eprintln!(
            "usage: manifest-lint <manifest.json> <asset_root> [--allow-unverified | --signing]"
        );
        return ExitCode::from(2);
    };
    let manifest = match read_manifest(manifest_path) {
        Ok(m) => m,
        Err(c) => return c,
    };
    let root = Path::new(asset_root);
    let errors = if signing {
        lint_for_signing(&manifest, root)
    } else {
        lint_with(&manifest, root, allow_unverified)
    };
    for e in &errors {
        println!("{e}");
    }
    if errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
