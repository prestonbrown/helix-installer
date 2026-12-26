---
description: Release the HelixScreen easy installer app: version bump, signing check, tag, draft build, smoke test, publish.
argument-hint: "[patch | minor | major | X.Y.Z]"
allowed-tools: ["Bash", "Read", "Edit", "Grep", "AskUserQuestion"]
---

# Release the easy installer

This releases the desktop app (`v*` tag -> `.github/workflows/release.yml` -> a draft GitHub
release with the macOS, Windows and Linux builds). It is not the HelixScreen release; that is
helixscreen's own `/release`. The printer list (`manifest/manifest.json`) publishes separately,
when `main` moves (`docs/SIGNING.md`).

Stop at the first failure. Never push to `main` or tag without Preston's go in this session.

## 1. Gather

- `git fetch --tags origin`; the release is cut from `origin/main`. It must contain `origin/engine`
  (`git merge-base --is-ancestor origin/engine origin/main`), or ask whether to merge engine first.
- Latest tag: `git tag -l 'v*' --sort=-v:refname | head -1`. Version argument: `patch`, `minor`,
  `major` or an exact `X.Y.Z`; none means `patch`.
- CI on the `origin/main` head must be green for `CI` and `Manifest`:
  `gh run list -b main -L 6 --json databaseId,workflowName,headSha,status,conclusion`. Red or
  running: stop. One exception: a `Manifest` run with status `waiting` is fine when its `lint` job
  passed (`gh run view <id> --json jobs`) and only `publish` waits for approval. For the first
  release with the printer list's keys it must be left waiting until step 5.
- Never approve `manifest-publish` for a run of the old `v0.1.0` tag, or re-run one. A tag's run uses
  the workflow and scripts of that tag, so it would run v0.1.0's code with the signing keys and
  bucket credentials within its reach.

## 2. Signing check (ask about every missing piece)

Read what is set, never the values:

```bash
R=prestonbrown/helix-installer
gh secret list -R $R                         # repository secrets
gh secret list -R $R --env manifest-publish  # environment secrets
gh variable list -R $R
grep -n 'pub const .*PUBKEY' crates/core/src/keys.rs
cargo run -q -p helix_installer_core --bin manifest-lint -- --check-keys
```

Build this table and show it:

| What | Needs | Effect when missing |
|---|---|---|
| Printer-list keys | `--check-keys` passes; env secrets `MANIFEST_SIGNING_KEY`, `MANIFEST_SIGNING_KEY_PASSWORD`, `MANIFEST_MLDSA_KEY`, `MANIFEST_SLHDSA_KEY`, `R2_*`; variable `MANIFEST_PUBLISH_ENABLED=true` | **Blocking.** The app trusts no printer list, so it can do nothing. Stop and walk Preston through `docs/SIGNING.md` steps 1-5. |
| In-app updater | `UPDATER_PUBKEY` non-empty in keys.rs; repo secrets `TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`; the printer-list keys above, which sign every update too | Installed copies never update themselves; users download each release by hand. |
| macOS | repo secrets `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY` (sign), plus `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` (notarize) | Gatekeeper blocks the .dmg until the user uses Privacy & Security > Open Anyway. |
| Windows | repo secrets `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT`, `AZURE_SIGNING_PROFILE` | SmartScreen warns until the user picks More info > Run anyway. |

Then, for each row that is not fully set, ask Preston with **AskUserQuestion** (one round, one
question per missing row): "Set it up now" (stop here and walk `docs/SIGNING.md` for that row:
the commands that need a secret are his to run, never paste a secret into this session) or
"Ship without it" (record it for the release notes). A partly set row (some of a group's secrets
but not all) is always a question: the workflow treats it as missing.

Two rules that are not choices:
- The updater key and the printer-list keys, once compiled in, are permanent: a new key strands
  every installed copy (`docs/SIGNING.md` "A new key").
  Adding `UPDATER_PUBKEY` is a code change on its own commit, through CI, before the tag.
- Approving the `manifest-publish` deployment of `publish-updater` ships the update to every
  installed copy within minutes, even while the GitHub release is a draft.

## 3. Version

The version lives in four places and the tag must name it (the release workflow refuses a tag that
does not match `crates/app/tauri.conf.json`):

- `crates/app/tauri.conf.json` `"version"`
- `ui/package.json` `"version"` (and `ui/package-lock.json`'s two top entries)
- `crates/app/Cargo.toml` and `crates/core/Cargo.toml` `version`, then `cargo update -w` so
  `Cargo.lock` follows

Bump all of them on a branch `release/vX.Y.Z` from `origin/main` (when that branch already exists
with the version set, use it as it is), commit
`release: vX.Y.Z`, push the branch and wait until its `CI` and `Manifest` runs are green
(`gh run list -b release/vX.Y.Z -L 2 --json workflowName,status,conclusion`, every 3 minutes). Then
fast-forward `main` to it (Preston's go) and push. This comes before the tag: the release workflow
refuses a tag whose commit is not on `main`.

The push to `main` starts `CI` and `Manifest` again. `CI` must go green. When the list or its keys
changed, `Manifest` stops at its `publish` job, waiting for approval: do not approve it here. Step 5
says when for the first release with these keys, step 7 for a list that needs this version. A later
push to `main` that also changes the list asks for an approval of its own, so push nothing in between.

## 4. Gates the workflow also runs (run them first, they are cheap)

```bash
python3 scripts/check_help_links.py                       # every help page live; no pending list
python3 scripts/publish_manifest.py --check               # published list matches staging
cargo run -q -p helix_installer_core --bin manifest-lint -- manifest/manifest.json manifest/img --signing
```

Any failure: stop. A non-empty `scripts/pending-help-pages.txt` means a linked page is not live yet.

## 5. Tag and build

```bash
git tag -a vX.Y.Z -m "HelixScreen Installer vX.Y.Z" <release commit> && git push origin vX.Y.Z
```

`v*` tags are protected by a ruleset (admins only), so the tag must be pushed as Preston's account.
Find the run with `gh run list -w release.yml -L 1`, then look every 3 minutes:

```bash
gh run view <id> --json status,jobs --jq '.status, (.jobs[] | "\(.name): \(.status) \(.conclusion)")'
```

The builds are done when every job but `publish-updater` is `completed success` and the run says
`waiting`: `publish-updater` waits for approval, so the run itself does not finish. Read the
job summaries: each build job lists exactly what came out signed and what did not. It must match
the step 2 answers; a mismatch (a secret thought set but reported missing) is a stop.

Now check whether the live printer list verifies for this build: run `docs/SIGNING.md` § "Checking
the live list by hand" from the release commit.

- **It verifies** (every release but the first with these keys): do NOT ask Preston to approve
  `publish-updater` yet, because that ships the update. It is approved in step 7.
- **It does not** (the first release with these keys): the draft can load no list, so the smoke test
  would fail. Approving now is safe only while nobody has a public build: every GitHub release is a
  draft (`gh release list`) and `https://releases.helixscreen.org/installer/app/latest.json` is 404.
  Otherwise stop and ask. Preston approves in this order, all before step 6:
  1. `publish-updater`, in the release run; wait until it is green.
  2. The printer list's `publish` job, in the `Manifest` run on `main` that has waited since step 3;
     wait until it is green. GitHub fails a run that waits 30 days: then re-run it and approve that.
  3. Check the live list again. It must verify now.

## 6. Smoke test (Preston)

Give Preston the draft release URL (`gh release view vX.Y.Z --json url`) and this checklist:

- macOS: download the `.dmg`, open it (Open Anyway if unsigned), run discovery, pick a printer,
  stop at the login screen.
- Windows: run the `.exe` or `.msi` (More info > Run anyway if unsigned), same steps.
- Linux: the AppImage, same steps (thelio can run it headless with `e2e/run-xvfb.sh` instead).
- On one machine: the version in the bottom-left corner reads X.Y.Z.

Wait for his result. Any failure: stop and leave the release as a draft. When the update already
went out in step 5, the fix needs a new version number.

## 7. Publish

The live printer list must verify for this build before anyone can download it: run
`docs/SIGNING.md` § "Checking the live list by hand" from the release commit once more. If it does
not, stop.

On his go:

```bash
gh release edit vX.Y.Z --draft=false
```

Then, if the updater is set up and step 5 did not already approve it, Preston approves the
`publish-updater` deployment in GitHub (Actions > the release run > Review deployments). Its "Sign the
bundles" step prints `all three signatures verify` for each bundle and for both lists. Check
`https://releases.helixscreen.org/installer/app/latest.json` names X.Y.Z. Then, from a copy of the
previous release (none exists for the first), press "Update and restart" once: it must come back as
X.Y.Z. A printer list that waited
for this version is approved after that, and checked the same way as above.

Release notes name every row from step 2 that shipped without signing, and how users get past it
(the download page at https://helixscreen.org/installer/ explains each).
