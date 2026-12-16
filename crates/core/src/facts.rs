// SPDX-License-Identifier: GPL-3.0-or-later

//! Facts gathered during identification, keyed by name.

use std::collections::BTreeMap;

pub type Facts = BTreeMap<String, serde_json::Value>;

/// The most characters kept of a free-text fact a printer reports for display or detection
/// only (its kinematics, MCU chip, OS codename): facts are saved with every run and go into
/// support bundles, so a host cannot plant a huge string there.
pub const MAX_TEXT_FACT: usize = 128;

/// `s`, cut to `MAX_TEXT_FACT` characters.
pub fn text_fact(s: &str) -> serde_json::Value {
    serde_json::Value::String(s.chars().take(MAX_TEXT_FACT).collect())
}
