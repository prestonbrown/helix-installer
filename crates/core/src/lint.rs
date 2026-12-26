// SPDX-License-Identifier: GPL-3.0-or-later

//! Static checks on a manifest, run in CI before it is signed and published.

use crate::cache::sha256_hex;
use crate::manifest::{Cond, Manifest, Printer, RecipeChoice, Step, Verified, WaitTarget};
use crate::version::FwVersion;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Component, Path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintError {
    /// The printer, recipe or artifact id the problem is in.
    pub subject: String,
    pub message: String,
}

impl fmt::Display for LintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.subject, self.message)
    }
}

/// How much hardware evidence a manifest must carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    /// Recipes not yet run on hardware.
    Staging,
    /// Every offered recipe has a verified run at its current digest, or awaits one.
    Published,
    /// As published, with nothing awaiting a run.
    Signing,
}

/// Strict lint, for the published list: every printer carries a `verified` record whose runs
/// cover each recipe it offers as that recipe now reads (or name it as awaiting a run), and no
/// image is an empty placeholder.
pub fn lint(m: &Manifest, asset_root: &Path) -> Vec<LintError> {
    lint_at(m, asset_root, Level::Published)
}

/// The published lint, with every recipe awaiting a hardware run an error: what is signed.
pub fn lint_for_signing(m: &Manifest, asset_root: &Path) -> Vec<LintError> {
    lint_at(m, asset_root, Level::Signing)
}

pub fn lint_with(m: &Manifest, asset_root: &Path, allow_unverified: bool) -> Vec<LintError> {
    let level = if allow_unverified {
        Level::Staging
    } else {
        Level::Published
    };
    lint_at(m, asset_root, level)
}

fn lint_at(m: &Manifest, asset_root: &Path, level: Level) -> Vec<LintError> {
    let allow_unverified = level == Level::Staging;
    let mut errs = Vec::new();
    let mut err = |subject: &str, message: String| {
        errs.push(LintError {
            subject: subject.to_string(),
            message,
        })
    };

    let removals: BTreeSet<&str> = m
        .printers
        .iter()
        .filter_map(|p| p.remove.as_ref())
        .flat_map(|r| r.recipes())
        .collect();
    let restores: BTreeSet<&str> = m
        .printers
        .iter()
        .flat_map(|p| {
            let restore = p.restore.iter().flat_map(|r| r.recipes());
            let remove = p.remove.iter().flat_map(|r| r.recipes());
            restore
                .chain(remove)
                .chain(p.restore_backup.iter().flat_map(|r| r.recipes()))
                .collect::<Vec<_>>()
        })
        .collect();

    let backups: BTreeSet<&str> = m
        .printers
        .iter()
        .filter_map(|p| p.backup.as_ref())
        .flat_map(|r| r.recipes())
        .collect();

    lint_app_version(m, &mut err);
    lint_restore_knows_helix(m, &mut err);

    for (id, a) in &m.artifacts {
        if a.sha256.len() != 64
            || !a
                .sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            err(id, "sha256 must be 64 characters of lowercase hex".into());
        }
        if !a.url.starts_with("https://") {
            err(id, "url must be https".into());
        }
    }

    for p in &m.printers {
        lint_printer(m, p, asset_root, level, &mut err);
    }

    for (id, steps) in &m.recipes {
        lint_recipe(
            m,
            id,
            steps,
            restores.contains(id.as_str()) || backups.contains(id.as_str()),
            asset_root,
            !allow_unverified,
            &mut err,
        );
        if removals.contains(id.as_str()) {
            backed_up_first(id, steps, &mut err);
        }
        if backups.contains(id.as_str()) {
            backs_up_only(id, steps, &mut err);
        }
    }
    errs
}

/// An app older than a step or printer field needs cannot run the list, so the list must say
/// so in `min_app_version`; the app then refuses it as too new instead of as malformed.
fn lint_app_version(m: &Manifest, err: &mut impl FnMut(&str, String)) {
    let Some(have) = FwVersion::parse(&m.min_app_version) else {
        err(
            "manifest",
            format!("min_app_version {:?} is not a version", m.min_app_version),
        );
        return;
    };
    let mut need = |subject: &str, what: &str, version: &str| {
        if FwVersion::parse(version).is_some_and(|v| v > have) {
            err(
                subject,
                format!(
                    "{what} needs installer {version}; raise min_app_version from {}",
                    m.min_app_version
                ),
            );
        }
    };
    for (id, steps) in &m.recipes {
        for (i, s) in steps.iter().enumerate() {
            need(
                id,
                &format!("step {i} ({})", s.type_name()),
                s.min_app_version(),
            );
        }
    }
    for p in &m.printers {
        need(
            &p.id,
            "remove, restores_to, restore_backup, backup or address_hint",
            p.min_app_version(),
        );
        need(
            &p.id,
            "a lacks condition or a contains with without",
            p.conditions_min_app_version(),
        );
    }
}

/// A recipe the "Remove HelixScreen" button runs takes a backup before it changes anything.
fn backed_up_first(id: &str, steps: &[Step], err: &mut impl FnMut(&str, String)) {
    let first = first_change(steps).unwrap_or(steps.len());
    if !steps[..first]
        .iter()
        .any(|s| matches!(s, Step::Backup { .. }))
    {
        err(
            id,
            "a removal recipe takes a backup step before it changes the printer".into(),
        );
    }
}

/// A recipe the "Back up this printer" button runs takes a backup and changes nothing else.
fn backs_up_only(id: &str, steps: &[Step], err: &mut impl FnMut(&str, String)) {
    if !steps.iter().any(|s| matches!(s, Step::Backup { .. })) {
        err(id, "a backup recipe has a backup step".into());
    }
    if let Some(i) = first_change(steps) {
        err(
            id,
            format!("a backup recipe changes nothing on the printer, but step {i} does"),
        );
    }
    if steps.iter().any(Step::commits) {
        err(id, "a backup recipe has no point of no return".into());
    }
}

/// Where the printer's facts pick between restore_backup recipes, or its one recipe names a
/// firmware, every backup and restore the printer runs names it too: one is then never written
/// onto the other, and a backup without a name never loses its printer config on the way back.
fn lint_backup_firmware(m: &Manifest, p: &Printer, err: &mut impl FnMut(&str, String)) {
    let Some(restores) = &p.restore_backup else {
        return;
    };
    let named = |r: &str| {
        let named_step =
            |s: &Step| matches!(s, Step::RestoreBackup { firmware, .. } if firmware.is_some());
        m.recipes
            .get(r)
            .is_some_and(|steps| steps.iter().any(named_step))
    };
    if restores.recipes().len() < 2 && !restores.recipes().into_iter().any(named) {
        return;
    }
    let mut used: Vec<&str> = p.recipes.iter().map(|c| c.recipe.as_str()).collect();
    for sel in [&p.restore, &p.remove, &p.backup, &p.restore_backup] {
        used.extend(sel.iter().flat_map(|r| r.recipes()));
    }
    used.sort_unstable();
    used.dedup();
    for name in used {
        let unnamed = m.recipes.get(name).into_iter().flatten().any(|s| {
            matches!(
                s,
                Step::Backup { firmware: None, .. } | Step::RestoreBackup { firmware: None, .. }
            )
        });
        if unnamed {
            err(
                &p.id,
                format!(
                    "restores by firmware, so every backup and restore names its firmware, but \
                     {name:?} does not"
                ),
            );
        }
    }
}

/// A restore leaves out what only works with HelixScreen there, so every one says how to tell.
fn lint_restore_knows_helix(m: &Manifest, err: &mut impl FnMut(&str, String)) {
    for (name, steps) in &m.recipes {
        let blind = |s: &Step| matches!(s, Step::RestoreBackup { helix: None, .. });
        if steps.iter().any(blind) {
            err(
                name,
                "restore_backup has no helix.installed, so a restore without HelixScreen would \
                 put its update entry back"
                    .into(),
            );
        }
        let unheld = |s: &Step| matches!(s, Step::RestoreBackup { helix: Some(h), .. } if h.service.is_none());
        if steps.iter().any(unheld) {
            err(
                name,
                "restore_backup has no helix.service, so a running HelixScreen would write its \
                 settings over the restored ones"
                    .into(),
            );
        }
    }
}

/// A backup kept on the printer can only be put back by a restore that looks in its folder.
fn lint_printer_backup_dirs(m: &Manifest, p: &Printer, err: &mut impl FnMut(&str, String)) {
    let used = p.recipes.iter().map(|c| c.recipe.as_str()).chain(
        p.restore
            .iter()
            .chain(p.remove.iter())
            .chain(p.backup.iter())
            .flat_map(|r| r.recipes()),
    );
    let mut kept: Vec<&str> = used
        .filter_map(|name| m.recipes.get(name))
        .flatten()
        .filter_map(|s| match s {
            Step::Backup { printer_dir, .. } => printer_dir.as_deref(),
            _ => None,
        })
        .collect();
    kept.sort_unstable();
    kept.dedup();
    if kept.is_empty() {
        return;
    }
    let Some(sel) = &p.restore_backup else {
        err(
            &p.id,
            format!(
                "keeps backups on the printer in {} but has no restore_backup recipe to put them back",
                kept.join(", ")
            ),
        );
        return;
    };
    let names = sel.recipes();
    let looks: Vec<&str> = names
        .iter()
        .filter_map(|name| m.recipes.get(*name))
        .flatten()
        .filter_map(|s| match s {
            Step::RestoreBackup { printer_dir, .. } => printer_dir.as_deref(),
            _ => None,
        })
        .collect();
    for dir in kept.into_iter().filter(|d| !looks.contains(d)) {
        err(
            &p.id,
            format!(
                "keeps backups on the printer in {dir}, but its restore_backup recipe {} does not look in {dir}",
                names
                    .iter()
                    .map(|n| format!("{n:?}"))
                    .collect::<Vec<_>>()
                    .join(" or ")
            ),
        );
    }
}

fn lint_printer(
    m: &Manifest,
    p: &Printer,
    asset_root: &Path,
    level: Level,
    err: &mut impl FnMut(&str, String),
) {
    let allow_unverified = level == Level::Staging;
    if !p.fallback.refuse {
        err(&p.id, "fallback.refuse must be true".into());
    }
    if p.fallback.doc.trim().is_empty() {
        err(&p.id, "fallback.doc is empty".into());
    }
    if let Some(photo) = &p.photo {
        check_image(&p.id, photo, asset_root, !allow_unverified, err);
    }
    // A refused printer only turns printers away: nothing installs, so nothing to restore
    // or verify.
    if p.refused {
        if !p.recipes.is_empty() || p.restore.is_some() {
            err(
                &p.id,
                "a refused printer has no recipes and no restore".into(),
            );
        }
        return;
    }
    // A restore puts back what an install replaced. A printer whose recipes only update the
    // HelixScreen its firmware ships never replaced anything, so it owes none.
    let only_updates = !p.recipes.is_empty()
        && p.recipes
            .iter()
            .all(|c| matches!(c.when.get("state"), Some(Cond::Exact(s)) if s == "helix"));
    match &p.restore {
        None if only_updates => {}
        None => err(&p.id, "printer has no restore recipe".into()),
        Some(r) => {
            for name in r.recipes() {
                if !m.recipes.contains_key(name) {
                    err(&p.id, format!("restore names unknown recipe {name:?}"));
                }
            }
        }
    }
    for name in p.remove.iter().flat_map(|r| r.recipes()) {
        if !m.recipes.contains_key(name) {
            err(&p.id, format!("remove names unknown recipe {name:?}"));
        }
    }
    let removals: Vec<&str> = p
        .restore
        .iter()
        .chain(p.remove.iter())
        .flat_map(|r| r.recipes())
        .collect();
    for name in p.restores_to.keys() {
        if !removals.contains(&name.as_str()) {
            err(
                &p.id,
                format!("restores_to names {name:?}, which is not its restore or remove recipe"),
            );
        }
    }
    for name in p.backup.iter().flat_map(|r| r.recipes()) {
        if !m.recipes.contains_key(name) {
            err(&p.id, format!("backup names unknown recipe {name:?}"));
        }
    }
    for name in p.restore_backup.iter().flat_map(|r| r.recipes()) {
        let writes_back = m.recipes.get(name).is_some_and(|steps| {
            steps
                .iter()
                .any(|s| matches!(s, Step::RestoreBackup { .. }))
        });
        if !writes_back {
            err(
                &p.id,
                format!("restore_backup names {name:?}, which has no restore_backup step"),
            );
        }
    }
    lint_printer_backup_dirs(m, p, err);
    lint_backup_firmware(m, p, err);
    match &p.verified {
        None if !allow_unverified => err(&p.id, "printer has no verified record".into()),
        Some(v) => {
            for run in &v.runs {
                if !p.recipes.iter().any(|c| c.recipe == run.recipe) {
                    err(
                        &p.id,
                        format!(
                            "verified run on {:?} names {:?}, which no choice offers",
                            run.printer, run.recipe
                        ),
                    );
                }
            }
            if !allow_unverified {
                lint_runs_cover_recipes(m, p, v, level, err);
            }
        }
        None => {}
    }
    for c in &p.recipes {
        if c.when.is_empty() {
            err(
                &p.id,
                format!(
                    "choice for {:?} has an empty when and never matches",
                    c.recipe
                ),
            );
        }
        if !m.recipes.contains_key(&c.recipe) {
            err(&p.id, format!("choice names unknown recipe {:?}", c.recipe));
        }
    }
    for (i, a) in p.recipes.iter().enumerate() {
        for b in &p.recipes[i + 1..] {
            if choices_overlap(a, b) {
                err(
                    &p.id,
                    format!(
                        "recipe choices {:?} and {:?} can match the same facts",
                        a.recipe, b.recipe
                    ),
                );
            }
        }
    }
}

/// Step fields that only say something to the user: a hardware run cannot tell good words from
/// bad, so changing them does not need another run.
const PROSE: &[&str] = &[
    "text",
    "message",
    "help",
    "reason",
    "doc",
    "image",
    "password_hint",
    "question",
    "label",
    "expected_s",
    "address_hint",
    "button",
    "heading",
    "finish",
    "fixable",
    "login_help",
    "detail",
];

/// The sha256 of what a recipe does: its steps with the user-facing words left out, and with
/// every field at its serde default (false, absent, empty) left out, so a field added to the
/// schema later does not change it. A verified run records it; any other change to the steps
/// makes the recipe unrun again.
pub fn behavior_sha256(steps: &[Step]) -> String {
    fn is_default(v: &Value) -> bool {
        match v {
            Value::Null | Value::Bool(false) => true,
            Value::Array(a) => a.is_empty(),
            Value::Object(o) => o.is_empty(),
            _ => false,
        }
    }
    fn strip(v: &mut Value) {
        match v {
            Value::Object(map) => {
                map.retain(|k, _| !PROSE.contains(&k.as_str()));
                map.values_mut().for_each(strip);
                map.retain(|_, v| !is_default(v));
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut v = serde_json::to_value(steps).unwrap_or_default();
    strip(&mut v);
    sha256_hex(&serde_json::to_vec(&v).unwrap_or_default())
}

/// Each recipe the printer offers, as it does now, must be one a verified run ran: a recipe
/// whose behavior changed after its run counts as never run. One named in `awaiting_rerun`
/// passes until the list is signed.
fn lint_runs_cover_recipes(
    m: &Manifest,
    p: &Printer,
    v: &Verified,
    level: Level,
    err: &mut impl FnMut(&str, String),
) {
    let mut seen = BTreeSet::new();
    for id in p
        .recipes
        .iter()
        .map(|c| c.recipe.as_str())
        .filter(|id| seen.insert(*id))
    {
        let Some(steps) = m.recipes.get(id) else {
            continue;
        };
        let digest = behavior_sha256(steps);
        let ran = v
            .runs
            .iter()
            .any(|r| r.recipe == id && r.behavior_sha256 == digest);
        let awaiting = v.awaiting_rerun.iter().any(|a| a == id);
        match (ran, awaiting) {
            (true, true) => err(
                &p.id,
                format!("{id:?} is marked awaiting_rerun but a verified run covers it ({digest})"),
            ),
            (false, true) if level == Level::Signing => err(
                &p.id,
                format!(
                    "{id:?} is awaiting a hardware run at {digest}, so the list cannot be signed"
                ),
            ),
            (false, false) if v.runs.iter().any(|r| r.recipe == id) => err(
                &p.id,
                format!("{id:?} changed since its verified run: no run has its digest {digest}"),
            ),
            (false, false) => err(
                &p.id,
                format!("{id:?} has no verified run at its digest {digest}"),
            ),
            _ => {}
        }
    }
    for a in &v.awaiting_rerun {
        if !p.recipes.iter().any(|c| &c.recipe == a) {
            err(
                &p.id,
                format!("awaiting_rerun names {a:?}, which no choice offers"),
            );
        }
    }
}

/// Two choices overlap when they constrain the same keys and every key is satisfiable by one
/// fact at once. Choices with different key sets are never reported, even where one is
/// strictly narrower than the other, so this under-reports; the first matching choice wins
/// in `identify`, so an order-dependent pair is not ambiguous at runtime.
fn choices_overlap(a: &RecipeChoice, b: &RecipeChoice) -> bool {
    if a.when.is_empty() || a.when.keys().ne(b.when.keys()) {
        return false;
    }
    a.when
        .iter()
        .all(|(k, ca)| jointly_satisfiable(ca, &b.when[k]))
}

/// True when `a` refuses a list element that `b` needs.
fn rules_out(a: &Cond, b: &Cond) -> bool {
    let Cond::Contains { without, .. } = a else {
        return false;
    };
    match b {
        Cond::Contains { contains, .. } => without.contains(contains),
        Cond::ContainsAll { contains_all, .. } => contains_all.iter().any(|c| without.contains(c)),
        _ => false,
    }
}

/// Pairs this cannot decide (a range against text conditions, say) count as satisfiable, so an
/// overlap is reported rather than missed.
fn jointly_satisfiable(a: &Cond, b: &Cond) -> bool {
    match (a, b) {
        _ if rules_out(a, b) || rules_out(b, a) => false,
        (Cond::Contains { .. } | Cond::ContainsAll { .. }, _)
        | (_, Cond::Contains { .. } | Cond::ContainsAll { .. }) => true,
        (Cond::Exact(x), Cond::Exact(y)) => x == y,
        (Cond::Lacks { lacks }, Cond::Exact(x)) | (Cond::Exact(x), Cond::Lacks { lacks }) => {
            x != lacks
        }
        (Cond::Prefix { prefix }, Cond::Exact(x)) | (Cond::Exact(x), Cond::Prefix { prefix }) => {
            x.starts_with(prefix.as_str())
        }
        (Cond::Prefix { prefix: p }, Cond::Prefix { prefix: q }) => {
            p.starts_with(q.as_str()) || q.starts_with(p.as_str())
        }
        (Cond::Not { not }, Cond::Exact(x)) | (Cond::Exact(x), Cond::Not { not }) => x != not,
        (Cond::NotPrefix { not_prefix }, Cond::Exact(x))
        | (Cond::Exact(x), Cond::NotPrefix { not_prefix }) => !x.starts_with(not_prefix.as_str()),
        (Cond::NotPrefix { not_prefix }, Cond::Prefix { prefix })
        | (Cond::Prefix { prefix }, Cond::NotPrefix { not_prefix }) => {
            !prefix.starts_with(not_prefix.as_str())
        }
        (Cond::NotPrefix { .. }, _) | (_, Cond::NotPrefix { .. }) => true,
        (Cond::Not { .. } | Cond::Lacks { .. }, _) | (_, Cond::Not { .. } | Cond::Lacks { .. }) => {
            true
        }
        (Cond::Prefix { .. }, Cond::Range(_)) | (Cond::Range(_), Cond::Prefix { .. }) => true,
        (Cond::Range(x), Cond::Range(y)) => x
            .sample_versions()
            .into_iter()
            .chain(y.sample_versions())
            .any(|v| x.matches(&v) && y.matches(&v)),
        _ => false,
    }
}

/// `published` also refuses an empty file: staging keeps 0-byte placeholders for pictures not
/// drawn yet, and a published list must not show one as a broken image.
fn check_image(
    subject: &str,
    rel: &str,
    root: &Path,
    published: bool,
    err: &mut impl FnMut(&str, String),
) {
    let path = Path::new(rel);
    let escapes = path.is_absolute()
        || path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::Prefix(_) | Component::RootDir
            )
        });
    if escapes {
        err(
            subject,
            format!("image {rel:?} must be a relative path inside the asset root"),
        );
    } else if !root.join(path).is_file() {
        err(
            subject,
            format!("image {rel:?} not found under the asset root"),
        );
    } else if published && root.join(path).metadata().is_ok_and(|m| m.len() == 0) {
        err(subject, format!("image {rel:?} is an empty placeholder"));
    }
}

/// An install or update is done only once HelixScreen is seen running, so it ends waiting for
/// it. A restore may end with the step that removes HelixScreen or puts the stock screen back.
/// A panel flashed over USB is seen running by its `serial_flash` step, which reads the version
/// it boots; an info step after it may tell the user what to do on the panel next.
fn ends_done(steps: &[Step], is_restore: bool) -> bool {
    match steps.last() {
        Some(Step::Info { .. }) => steps
            .iter()
            .rev()
            .skip(1)
            .find(|s| !matches!(s, Step::Info { .. }))
            .is_some_and(|s| matches!(s, Step::SerialFlash { .. })),
        Some(last) => is_terminal(last, is_restore),
        None => false,
    }
}

fn is_terminal(s: &Step, is_restore: bool) -> bool {
    match s {
        // A restore ends once the printer is back after the restart that starts its own screen.
        Step::WaitFor { target, .. } => {
            *target == WaitTarget::HelixService
                || (is_restore && *target == WaitTarget::KlipperRestart)
        }
        Step::SerialFlash { .. } => true,
        Step::Backup { .. }
        | Step::HelixInstall { .. }
        | Step::MoonrakerUpdate { .. }
        | Step::Require { .. }
        | Step::SshRun { .. }
        | Step::RestoreBackup { .. }
        | Step::MoonrakerGcode { .. } => is_restore,
        _ => false,
    }
}

/// The first step that changes the printer, which the commit must come at or before so a
/// failure from there on is shown as a half-changed printer (Recovery), never "nothing was
/// changed". Commands, G-code, Moonraker updates and installs change it. Writing a stick does
/// not: it only touches the user's drive. Neither does keeping print files: setting them aside
/// adds hard links and leaves every file where it was, and a restore only moves what an earlier
/// set-aside hid back into view. A backup only reads the printer (a copy kept on it is a new
/// hidden folder); writing one back does change it. The first user action after a stick is
/// written is where the user puts the stick in and the printer flashes itself, so it counts as a
/// change.
fn first_change(steps: &[Step]) -> Option<usize> {
    let mut stick_written = false;
    steps.iter().position(|s| match s {
        Step::SshRun { .. }
        | Step::MoonrakerGcode { .. }
        | Step::MoonrakerUpdate { .. }
        | Step::RestoreBackup { .. }
        | Step::HelixInstall {
            dry_run: false,
            check: false,
            ..
        }
        | Step::SerialFlash { .. } => true,
        Step::WriteStick { .. } => {
            stick_written = true;
            false
        }
        Step::UserAction { .. } => stick_written,
        _ => false,
    })
}

/// A `helix_install` resolves its release, and refuses one it cannot install, before it acts. One
/// after the point of no return would refuse a half-changed printer, so each must be covered by
/// a `helix_install` before the commit that resolves the same release: the same platform and
/// channel, as a check (a new install) or a dry run of the same mode.
fn release_checked_before(
    id: &str,
    steps: &[Step],
    commit: usize,
    err: &mut impl FnMut(&str, String),
) {
    for (i, s) in steps.iter().enumerate().skip(commit + 1) {
        let Some(install) = InstallRelease::of(s) else {
            continue;
        };
        let covered = steps[..commit]
            .iter()
            .filter_map(InstallRelease::of)
            .any(|before| before == install);
        if !covered {
            err(
                id,
                format!(
                    "step {i} installs HelixScreen after the point of no return (step {commit}), \
                     but no helix_install before the commit checks the same release (platform, \
                     channel and mode); add one with check: true"
                ),
            );
        }
    }
}

/// The engine asks whether the printer is printing before every `ssh_run` and `moonraker_gcode`,
/// and only those two: no other command a recipe carries may restart the printer.
fn restarts_only_when_checked(id: &str, steps: &[Step], err: &mut impl FnMut(&str, String)) {
    for (i, s) in steps.iter().enumerate() {
        let commands: Vec<&str> = match s {
            Step::Probe { ssh: Some(c), .. } => vec![c],
            Step::Backup {
                moonraker: Some(m), ..
            }
            | Step::RestoreBackup { moonraker: m, .. } => vec![&m.stop, &m.start],
            _ => continue,
        };
        if commands.into_iter().any(restarts_printer) {
            err(
                id,
                format!(
                    "step {i} ({}) restarts the printer without the check that it is not \
                     printing; restart it in an ssh_run step",
                    s.type_name()
                ),
            );
        }
    }
}

/// A word in `command` restarts or turns off a Linux host.
fn restarts_printer(command: &str) -> bool {
    const WORDS: [&str; 6] = [
        "reboot",
        "poweroff",
        "halt",
        "shutdown",
        "telinit",
        "sysrq-trigger",
    ];
    let words: Vec<&str> = command
        .split(|c: char| !(c.is_ascii_alphanumeric() || "-_.".contains(c)))
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().any(|w| WORDS.contains(w))
        || words
            .windows(2)
            .any(|w| w[0] == "init" && matches!(w[1], "0" | "6"))
}

/// What decides the release a `helix_install` resolves: its platform, channel and mode. A
/// check resolves a new install.
#[derive(PartialEq)]
struct InstallRelease {
    platform: serde_json::Value,
    channel: Option<crate::manifest::Channel>,
    update: bool,
    uninstall: bool,
}

impl InstallRelease {
    fn of(s: &Step) -> Option<InstallRelease> {
        match s {
            Step::HelixInstall {
                platform,
                channel,
                update,
                uninstall,
                ..
            } => Some(InstallRelease {
                platform: serde_json::to_value(platform).unwrap_or_default(),
                channel: *channel,
                update: *update,
                uninstall: *uninstall,
            }),
            _ => None,
        }
    }
}

/// After the commit the runner only lets a step act on the printer once probes since the
/// commit or the last `wait_for` identify it again; a recipe without such a probe stops there
/// on every printer.
fn stale_after_commit(id: &str, steps: &[Step], commit: usize, err: &mut impl FnMut(&str, String)) {
    let mut probed = false;
    for (i, s) in steps.iter().enumerate().skip(commit + 1) {
        match s {
            Step::Probe { .. } => probed = true,
            Step::WaitFor { .. } => probed = false,
            _ if s.acts_on_printer() && !probed => err(
                id,
                format!(
                    "step {i} acts on the printer after the commit, but no probe since the \
                     commit or the last wait_for re-identifies it"
                ),
            ),
            _ => {}
        }
    }
}

/// Files set aside before the commit are only safe once a restore of the same folder runs after
/// it: a set-aside after the commit is too late for the step it guards against, and one with no
/// restore leaves the files hidden.
fn kept_gcodes_come_back(
    id: &str,
    steps: &[Step],
    commit: Option<usize>,
    err: &mut impl FnMut(&str, String),
) {
    for (i, s) in steps.iter().enumerate() {
        let Step::KeepGcodes {
            dir,
            into,
            restore: false,
            ..
        } = s
        else {
            continue;
        };
        if commit.is_none_or(|c| i >= c) {
            err(
                id,
                format!("step {i}: keep_gcodes sets files aside after the commit (or with none)"),
            );
        }
        let restored = steps[i + 1..].iter().any(|r| {
            matches!(r, Step::KeepGcodes { dir: d, into: n, restore: true, .. } if d == dir && n == into)
        });
        if !restored {
            err(
                id,
                format!("step {i}: keep_gcodes sets files aside, and no later keep_gcodes restore of {dir} into {into:?} puts them back"),
            );
        }
    }
}

fn lint_recipe(
    m: &Manifest,
    id: &str,
    steps: &[Step],
    is_restore: bool,
    asset_root: &Path,
    published: bool,
    err: &mut impl FnMut(&str, String),
) {
    match steps.last() {
        None => err(id, "recipe has no steps".into()),
        Some(_) if !ends_done(steps, is_restore) && is_restore => err(
            id,
            "last step does not leave the run done or refused".into(),
        ),
        Some(_) if !ends_done(steps, is_restore) => err(
            id,
            "an install or update must end with a wait_for helix_service step (or, for a panel \
             flashed over USB, its serial_flash step), so it is done only once HelixScreen runs"
                .into(),
        ),
        _ => {}
    }
    let commits: Vec<usize> = (0..steps.len()).filter(|&i| steps[i].commits()).collect();
    if commits.len() > 1 {
        err(id, "more than one step has commits: true".into());
    }
    if let Some(first) = first_change(steps) {
        match commits.first() {
            None => err(
                id,
                format!("step {first} changes the printer but no step has commits: true"),
            ),
            Some(&c) if c > first => err(
                id,
                format!(
                    "step {c} has commits: true after the first step that changes the printer \
                     (step {first})"
                ),
            ),
            _ => {}
        }
    }
    restarts_only_when_checked(id, steps, err);
    if let Some(&c) = commits.first() {
        stale_after_commit(id, steps, c, err);
        release_checked_before(id, steps, c, err);
    }
    kept_gcodes_come_back(id, steps, commits.first().copied(), err);
    if let Some(&c) = commits.first() {
        for (i, s) in steps.iter().enumerate().skip(c) {
            if matches!(s, Step::Backup { .. }) {
                err(
                    id,
                    format!(
                        "step {i}: backup comes at or after the point of no return (step {c}); \
                         a backup protects only what has not changed yet"
                    ),
                );
            }
        }
    }
    let artifact = |name: &str, err: &mut dyn FnMut(&str, String)| {
        if !m.artifacts.contains_key(name) {
            err(id, format!("references unknown artifact {name:?}"));
        }
    };
    for (i, s) in steps.iter().enumerate() {
        if let Step::Info {
            button,
            heading,
            finish,
            commits,
            ..
        } = s
        {
            if *finish && *commits {
                err(
                    id,
                    format!("step {i}: an info that finishes the run cannot have commits: true"),
                );
            }
            if *finish && i + 1 != steps.len() {
                err(
                    id,
                    format!("step {i}: an info that finishes the run is its last step"),
                );
            }
            if button.is_some() != heading.is_some() || (*finish && button.is_some()) {
                err(
                    id,
                    format!("step {i}: a warning names both its button and its heading, and does not finish the run"),
                );
            }
        }
        match s {
            Step::Download { artifact: a, .. } => artifact(a, err),
            Step::WriteStick {
                artifacts, rename, ..
            } => {
                artifacts.iter().for_each(|a| artifact(a, err));
                rename.keys().for_each(|a| artifact(a, err));
            }
            Step::Info {
                image: Some(img), ..
            }
            | Step::UserAction {
                image: Some(img), ..
            } => check_image(id, img, asset_root, published, err),
            Step::Ask { choices, .. } => {
                for img in choices.iter().filter_map(|c| c.image.as_deref()) {
                    check_image(id, img, asset_root, published, err);
                }
            }
            Step::SshLogin { logins, .. }
                if logins
                    .iter()
                    .any(|l| l.passphrase.is_some() || l.sudo_password.is_some()) =>
            {
                err(
                    id,
                    format!(
                        "step {i}: a manifest login names no passphrase or sudo_password; \
                         those are typed by the user"
                    ),
                )
            }
            // An install erases a panel that does not run HelixScreen; the user hears it first.
            Step::SerialFlash { update: false, .. }
                if !steps[..i].iter().any(|s| matches!(s, Step::Info { .. })) =>
            {
                err(
                    id,
                    format!(
                        "step {i}: serial_flash erases a panel that does not run HelixScreen, so an \
                         info step before it must say so"
                    ),
                )
            }
            Step::Probe { .. } if s.probe().is_none() => err(
                id,
                format!("step {i}: probe needs exactly one of moonraker, ssh+fact, tcp_port+fact, serial"),
            ),
            _ => {}
        }
        if let Some(problem) = s.shape_error() {
            err(id, format!("step {i}: {problem}"));
        }
    }
}
