// SPDX-License-Identifier: GPL-3.0-or-later

//! How far a search for printers has got, readable while it runs: the addresses tried out of
//! all of them, the ones that answered, then the printers among them being asked what they are.

use serde::Serialize;
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStage {
    /// Knocking on every address for a printer's port.
    Looking,
    /// Asking the addresses that answered what printer they are.
    Asking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SearchView {
    pub stage: SearchStage,
    pub addresses: u32,
    pub tried: u32,
    pub answered: u32,
    /// Printers asked so far, of `answered`.
    pub asked: u32,
    /// When the search began, in seconds since the epoch.
    pub since_unix: u64,
}

/// Counts a search as it runs. A fresh one says nothing until `begin`.
#[derive(Debug, Default)]
pub struct SearchProgress {
    view: Mutex<Option<SearchView>>,
}

impl SearchProgress {
    fn with(&self, f: impl FnOnce(&mut SearchView)) {
        if let Some(v) = self.view.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            f(v);
        }
    }

    pub fn begin(&self, since_unix: u64) {
        *self.view.lock().unwrap_or_else(|e| e.into_inner()) = Some(SearchView {
            stage: SearchStage::Looking,
            addresses: 0,
            tried: 0,
            answered: 0,
            asked: 0,
            since_unix,
        });
    }

    pub(crate) fn addresses(&self, n: usize) {
        self.with(|v| v.addresses += n as u32);
    }

    pub(crate) fn tried(&self, answered: bool) {
        self.with(|v| {
            v.tried += 1;
            v.answered += u32::from(answered);
        });
    }

    /// The knocking is over: what answered is asked next.
    pub(crate) fn asking(&self, answered: usize) {
        self.with(|v| {
            v.stage = SearchStage::Asking;
            v.answered = v.answered.max(answered as u32);
        });
    }

    pub(crate) fn asked(&self) {
        self.with(|v| v.asked += 1);
    }

    /// The search ended; nothing is shown until the next one begins.
    pub fn end(&self) {
        *self.view.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn view(&self) -> Option<SearchView> {
        *self.view.lock().unwrap_or_else(|e| e.into_inner())
    }
}
