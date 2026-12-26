# Signing and publishing the printer list

The app acts on a printer list (`manifest/manifest.json`) or printer database
(`manifest/printer_database.json`) only when three signatures verify, all of them, against the keys
compiled into it (`PRINTER_LIST_KEYS` in `crates/core/src/keys.rs`):

| Signature | Public key file in `crates/core/src/keys/` | Secret in `manifest-publish` |
|---|---|---|
| Ed25519 (minisign, prehashed) | `printer-list.pub` | `MANIFEST_SIGNING_KEY`, `MANIFEST_SIGNING_KEY_PASSWORD` |
| ML-DSA-87 | `printer-list-pq.pub` | `MANIFEST_MLDSA_KEY` |
| SLH-DSA-SHAKE-128f | `printer-list-pq.pub` | `MANIFEST_SLHDSA_KEY` |

They are not HelixScreen's release keys and must never be. `manifest-lint --check-keys` refuses a
key used for both. They also sign the installer's own updates ("In-app updater" below). A signature also names what it covers, so neither file passes as the other or as
a release list even under one key: the post-quantum context string is
`helixscreen-installer-list-v1`, and the trusted comment is exactly
`file:installer/<file name> signed:<Unix seconds>`. An app update has a context and a comment of its
own.

**The signatures file.** `<file>.<sha256 of the file>.sig` beside the file holds the four `.minisig`
lines, then the `.pqsig` lines (HelixScreen's format, below). Its name comes from the file's own
bytes and it is uploaded first, so whoever reads a list, old or new, finds the signatures that
belong to it. The app reads at most 4 MiB of a list and 64 KiB of signatures.

**Old lists.** A signature never expires, so a list with a withdrawn recipe stays validly signed.
The app refuses a list or database signed before the newest one it has accepted and uses its saved
copy instead (30 days at most). A first launch has nothing to compare with: whoever controls its
connection to releases.helixscreen.org can serve it any list ever signed for its version. No build
carries a minimum signing time, which would close that; add one when a list is withdrawn for safety.
A database older than the copy built into the app is never used, first launch included. Publishing
an earlier list again works, because publishing signs it anew.

A list signed with a time in the future would make every app that read it refuse the lists that
follow, so the publish job signs nothing when its clock is more than an hour off the public server's
(`scripts/check_clock.py`).

**What the signatures do not cover.**

- The pictures in `installer/img/` are not signed, and the app sets no content policy (`"csp": null`
  in `crates/app/tauri.conf.json`). Whoever can write to the bucket can change an instruction
  picture. They are only ever loaded as images.
- All three private keys and the bucket credentials sit in the one `manifest-publish` environment.
  Three algorithms protect against a broken algorithm or one leaked key, not against one bad run
  that a reviewer approved.

`.github/workflows/manifest.yml` lints the list on every push and pull request and signs with
throwaway keys to prove the tools. On a push to `main` it signs both files, checks them with the
app's own verifier and uploads them to `installer/` in the release bucket, after a reviewer approves
the `manifest-publish` environment. Every job that signs runs on `ubuntu-26.04` by name and stops
at its first step when OpenSSL there is older than 3.5. The two that hold the real keys build the
verifier without a cache and run it only after the keys are deleted.

**Until the keys are set nothing half works.** `printer-list-pq.pub` starts as a placeholder. With
it the app accepts no list, a release build of the app does not compile, `release.yml` builds
nothing, and the publish job uploads nothing. A missing secret, or one that is not the pair of a
committed public key, also stops the publish job, and stops `release.yml` before the update is
offered.

## 1. The Ed25519 key

`printer-list.pub` holds it, and its private half is in the environment. It was made once, offline:

```sh
minisign -G -p helix-installer.pub -s helix-installer.key
```

## 2. The two post-quantum keys

On a trusted Linux machine with OpenSSL 3.5 or later (`openssl version`), from the root of a
checkout of the branch to be released:

```sh
scripts/gen-printer-list-keys.sh ~/.helixscreen-release-key/printer-list
```

It writes the two private keys there (mode 600, not password-protected: keep the folder and its
backup on encrypted disks) and the public halves to `crates/core/src/keys/printer-list-pq.pub`, and
proves each pair by signing a test file. It never replaces a key. A run that fails deletes the
private keys it made, so run it again. Check the result, back it up, and commit the public file:

```sh
cargo run -p helix_installer_core --bin manifest-lint -- --check-keys
BACKUP=/path/to/backup     # a folder that already exists, on an encrypted offline disk
cp -r ~/.helixscreen-release-key/printer-list "$BACKUP/"
diff -r ~/.helixscreen-release-key/printer-list "$BACKUP/printer-list" && echo identical
git commit -m "keys: the printer list's post-quantum public keys" -- crates/core/src/keys/printer-list-pq.pub
```

When `$BACKUP` does not exist, `cp` names the copy after it and `diff` finds no `printer-list`. A FAT
or exFAT disk does not keep the files' permissions, so anyone who can read that disk can read them.

The commit counts once it is merged to `main` and pushed. Every build from then on trusts exactly
those keys. Changing one later strands every installed copy: it refuses the new lists, and it refuses
the update that would bring it the new keys. Treat them as permanent. "A new key" below says what a
change would take.

## 3. Create the environment with a required reviewer

```sh
gh api -X PUT repos/prestonbrown/helix-installer/environments/manifest-publish \
  -F "reviewers[][type]=User" -F "reviewers[][id]=$(gh api user --jq .id)" \
  -F "deployment_branch_policy[protected_branches]=false" \
  -F "deployment_branch_policy[custom_branch_policies]=true"
gh api -X POST repos/prestonbrown/helix-installer/environments/manifest-publish/deployment-branch-policies \
  -f name=main
gh api -X POST repos/prestonbrown/helix-installer/environments/manifest-publish/deployment-branch-policies \
  -f name='v*' -f type=tag
```

The `main` policy admits the printer-list publish. The `v*` tag policy admits the release
workflow's `publish-updater` job, which runs from the release tag (`refs/tags/v...`), not a
branch; without it that job is never allowed to deploy. The printer-list job still runs only on
a push to `main` (its own `if:`), so the tag policy opens the environment to nothing else.

## 4. Add the secrets to that environment

Environment secrets are only readable by a publish job a reviewer has approved.

```sh
R=prestonbrown/helix-installer
gh secret set MANIFEST_SIGNING_KEY --env manifest-publish -R $R < helix-installer.key
gh secret set MANIFEST_SIGNING_KEY_PASSWORD --env manifest-publish -R $R   # prompts
gh secret set MANIFEST_MLDSA_KEY --env manifest-publish -R $R < ~/.helixscreen-release-key/printer-list/printer-list-mldsa87.pem
gh secret set MANIFEST_SLHDSA_KEY --env manifest-publish -R $R < ~/.helixscreen-release-key/printer-list/printer-list-slhdsa-shake-128f.pem
gh secret set R2_ACCESS_KEY_ID --env manifest-publish -R $R
gh secret set R2_SECRET_ACCESS_KEY --env manifest-publish -R $R
gh secret set R2_ACCOUNT_ID --env manifest-publish -R $R
```

The R2 values are the same ones the HelixScreen release workflow uses; the token needs write
access to the release bucket. Optional variables (environment or repository): `R2_BUCKET_NAME`
(default `helixscreen-releases`) and `R2_PUBLIC_URL` (default `https://releases.helixscreen.org`),
where the job downloads what it published and verifies it again.

## 5. Turn publishing on

The publish job is skipped until this repository variable is set, so CI stays green before
signing is configured:

```sh
gh variable set MANIFEST_PUBLISH_ENABLED --body true -R prestonbrown/helix-installer
```

## 6. Publish

Merge to `main`, approve the `manifest-publish` deployment when GitHub asks. The job writes
`installer/img/`, then `installer/printer_database.json` and `installer/manifest.json`, each after
its signatures file. The app fetches `https://releases.helixscreen.org/installer/manifest.json`; set
`HELIX_INSTALLER_MANIFEST` to point a development build elsewhere.

**The first release with these keys.** Its app reads no list signed before they existed, so the draft
cannot be tried until a new list is live. The order is:

1. Fast-forward `main` to the release commit and push. The `Manifest` run stops at `publish`, waiting
   for approval. Leave it waiting: until step 3 `latest.json` offers no app that can read the list.
2. Push the tag. The release run builds the draft and stops at `publish-updater`, waiting too.
3. Approve `publish-updater` and wait until it is green.
4. Approve `publish` in the waiting `Manifest` run and wait until it is green.
5. Check the live list (below), and only then run the smoke test.

Approving before the test is safe only while nobody has a public build. Later releases are tried first and approved after, as long as the live list still
verifies for them (`.claude/commands/release.md` steps 5 to 7).

A list that raises `min_app_version` above the live list's is refused until the app's
`latest.json` offers that version or newer (`scripts/check_app_ready.py`): release the app
first, then merge the list. An app older than a live list's `min_app_version` shows "Update the
installer" and never falls back to its cached list.

The printer database is uploaded by the same job and has no `min_app_version` of its own: an app
refuses a published database holding a heuristic type it does not know and uses its cached or
built-in copy. So a new type is scored by a released app first, and only then does a database that
uses it go to `main`.

## Checking the live list by hand

With the keys this checkout compiles in, in an empty folder:

```sh
U=https://releases.helixscreen.org/installer
for f in manifest.json printer_database.json; do
  curl -fsS -o $f $U/$f
  sig=$f.$(sha256sum < $f | cut -c1-64).sig
  curl -fsS -o $sig $U/$sig
  manifest-lint --verify-list $f     # "all three signatures verify, signed at ..."
done
```

`manifest-lint` is `target/debug/manifest-lint` after
`cargo build -p helix_installer_core --bin manifest-lint`.

## A list of your own for development

Make throwaway keys, sign with them, and point a debug build at the result:

```sh
minisign -G -W -p dev.pub -s dev.key
echo "untrusted comment: placeholder" > dev-pq.pub
scripts/gen-printer-list-keys.sh /tmp/dev-list-keys dev-pq.pub
MANIFEST_SIGNING_KEY=$(cat dev.key) \
  MANIFEST_MLDSA_KEY=$(cat /tmp/dev-list-keys/printer-list-mldsa87.pem) \
  MANIFEST_SLHDSA_KEY=$(cat /tmp/dev-list-keys/printer-list-slhdsa-shake-128f.pem) \
  scripts/sign-printer-list.sh --mode publish --verifier target/debug/manifest-lint \
  --pubkey dev.pub --pq-pubkey dev-pq.pub manifest.json
export HELIX_INSTALLER_MANIFEST=$PWD/manifest.json
export HELIX_INSTALLER_PUBKEY=$PWD/dev.pub HELIX_INSTALLER_PQ_PUBKEY=$PWD/dev-pq.pub
```

# HelixScreen release lists

Before it trusts any hash in a HelixScreen release list (`releases.helixscreen.org/<channel>/manifest.json`:
the tarball a `helix_install` uploads, the K-Touch zip a `serial_flash` writes), the app fetches the
two signature files beside it and requires all three signatures in them to verify against
`RELEASE_KEYS` in `crates/core/src/keys.rs`, the rule HelixScreen's own updater applies:

| File | Signatures | Checked by |
|------|------------|------------|
| `manifest.json.minisig` (prehashed) | Ed25519 | `minisign-verify`, `crates/core/src/manifest_sig.rs` |
| `manifest.json.pqsig` | ML-DSA-87 and SLH-DSA-SHAKE-128f | `ml-dsa` and `slh-dsa`, `crates/core/src/pq_sig.rs` |

A file that is missing, damaged or too large, a signature made with another key or for another
channel, or a list changed after signing stops the step before anything is downloaded or sent to
the printer. No setting accepts fewer signatures. The dev keys are trusted on the dev channel only,
which no recipe can name.

A signed list's `installer` entry (`{url, sha256, size}`, written by HelixScreen's
`generate-manifest.sh --installer`) is where `helix_install` takes `install.sh` and its hash
from. A script that does not match that hash or size, or that cannot be fetched from that URL,
stops the step before anything is sent.

A list with no `installer` entry (the 1.1.5 list) still covers `install.sh`: every platform build
it hashes holds one. `helix_install` downloads the printer's build, checks it against the list's
`sha256`, and only then takes the top-level `install.sh` out of it: one plain file of at most
8 MiB, never a link or one of two entries of that name. A removal downloads the build for this
(28 MB to 83 MB for 1.1.5), of which only `install.sh` goes to the printer. A removal that has no
build or no `install.sh` to take is refused, with the guide to removing HelixScreen by hand.

A K-Touch zip the list does not name is not written.

No hash comes from GitHub, so its release assets play no part in what the installer runs or
writes. Downloads are cut off past the size the list gives, or 1 GiB where nothing states one.

Out of scope: a host serving an older list whose signature still verifies (a hold-back). The
signature proves a list genuine, not that it is the newest.

The HelixScreen release workflow signs the lists with keys of its own (minisign key id
`A91F86E5AB692257` and its post-quantum pair, held offline), separate from the printer-list key above. Its setup, the
reviewer-gated `release-signing` environment and the secrets, is in the HelixScreen repository
(`docs/devel/RELEASE_SIGNING.md`).

The public halves are HelixScreen's `.github/release-minisign.pub`, `release-minisign-dev.pub`,
`release-pq.pub` and `release-pq-dev.pub`; the two post-quantum files are copied unchanged into
`crates/core/src/keys/`. A build installs nothing from a channel whose list lacks a signature, so it
ships only after the published lists all pass:

```sh
for c in stable beta dev; do
  for e in "" .minisig .pqsig; do
    curl -fsS -o $c.json$e https://releases.helixscreen.org/$c/manifest.json$e
  done
  cargo run -p helix_installer_core --bin manifest-lint -- --verify-release $c $c.json
done
```

There is no version cutoff, because an unsigned list names its own version and could claim any.

# Signing the app and the updater

`.github/workflows/release.yml` runs on a `v*` tag, or by hand (`gh workflow run release.yml
--ref engine`), and leaves a **draft** release with the Windows `.msi` and `.exe`, the macOS
`.dmg` (universal) and the Linux AppImage and `.deb`. Every signing step switches on only
when its secrets exist; with none set the build still succeeds and each job's summary lists
what came out unsigned. Nothing below is required to build.

The signing secrets reach only the step that checks which of them are set and the Tauri build
step itself, through `scripts/tauri-signed.cjs`, which passes on only the ones switched on. No
dependency install, cache or toolchain action runs with them in its environment. The Rust and
npm builds that run inside the Tauri step do see them; `Cargo.lock` and `package-lock.json` pin
what those are. Every third-party action is pinned to a commit.

Set repository secrets with `gh secret set NAME -R prestonbrown/helix-installer`.

## In-app updater

An update replaces the app only when four signatures verify over the downloaded file: Tauri's own
(Ed25519, `UPDATER_PUBKEY`), then the three the printer list needs, by the same keys
(`PRINTER_LIST_KEYS`), checked by `crates/core/src/app_update.rs` between the download and the
install. Nothing is written over the app or run before that, and what is installed is the checked
bytes in memory.

| Published file | Target | Kind | Offered to |
|---|---|---|---|
| `*_amd64.AppImage` | `linux-x86_64` | `appimage` | AppImage copies |
| `*_aarch64.AppImage` | `linux-aarch64` | `appimage` | AppImage copies |
| `*-setup.exe` | `windows-x86_64` | `nsis` | copies installed by the `.exe` |
| `*.app.tar.gz` | `darwin-universal` | `app` | every Mac copy |

- The signatures file is `<bundle>.<sha256 of the bundle>.sig`, in the printer list's format, at most
  64 KiB. The post-quantum context string is `helixscreen-installer-app-v1`, and the trusted comment is
  exactly `file:installer/app version:<version> target:<target> kind:<kind> signed:<Unix seconds>`.
- The signed version must be the one offered and newer than the running copy, so a forged
  `latest.json` cannot pass an old bundle off as a new version. Tauri's own signature must name that
  version as well, which the Tauri CLI writes.
- Nothing hangs: a download that receives nothing for 30 seconds, or a startup check that takes more
  than a minute, is given up and the app stays as it is. At most 256 MiB of a bundle (the largest
  published is 88 MB) and 64 KiB of `latest.json` (about 3 KB) are read.
- A copy installed from a `.deb`, `.rpm` or `.msi` has no bundle of its kind. It says so and points to
  the download page.
- The app is not replaced while a run on a printer is under way, waiting for an answer included. It
  looks when the user asks and again after the download, and from then on no run can start or go on.
- A refusal leaves the app as it is and says so, with the download page. The update stays on offer.
- A debug build takes `HELIX_INSTALLER_PUBKEY` and `HELIX_INSTALLER_PQ_PUBKEY` in place of the three
  keys, as for the list. A release build ignores them.

The app checks `https://releases.helixscreen.org/installer/app/latest.json` once at startup,
using the public key compiled in as `UPDATER_PUBKEY` in `crates/core/src/keys.rs` (key id
D8AE33886DE28278). A blank key switches the check off and the app shows nothing.

```sh
cd ui && npx tauri signer generate -w ~/helix-installer-updater.key
```

Choose a password. The command prints the public key and writes the private one to the file.

```sh
R=prestonbrown/helix-installer
gh secret set TAURI_SIGNING_PRIVATE_KEY -R $R < ~/helix-installer-updater.key
gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD -R $R   # prompts
```

Paste the public key into `UPDATER_PUBKEY` and commit; builds from then on check for updates.
Changing it later strands every installed copy, so treat it as permanent and back the private
key up offline.

**A new key.** An installed copy trusts exactly the keys it was built with. To change one, release a
version signed with the old keys that has the new ones compiled in. Copies that install it follow
the new keys from then on. `latest.json` names only one version, so a copy that has not updated
before the next release is stranded and must be replaced by hand: leave that version on offer for
as long as possible. Between it and the next one, a printer list can be signed for only one of the
two groups. `publish-updater` checks with the keys of the version it releases, so as it stands it
refuses such a release and needs changing first. If the old keys are lost, every copy must be replaced by hand.

With `TAURI_SIGNING_PRIVATE_KEY` set the release builds updater bundles and `.sig` files, and
the `publish-updater` job signs each bundle with the printer list keys, has the app's own verifier
accept every one (`manifest-lint --verify-app`), and uploads the bundles and signatures to
`installer/app/<version>/` in the release bucket, then `latest.json`. It runs after you approve the
`manifest-publish` deployment (same environment and R2 secrets as the printer list above; the
environment needs the `v*` tag policy from step 3). The version comes from `crates/app/tauri.conf.json`, and the job refuses a tag that does not name it
(`v0.2.0` for `"version": "0.2.0"`). Bump the version before tagging. A tag whose commit is not on
`main` is refused before anything is built. The job runs only for a tag; a manual run of the
workflow on a branch builds the bundles, leaves a draft release named `dispatch-<run id>` and
publishes no update. A release without a signed bundle for all five platforms is refused too.

**What the approval signs.** The bundles are the `updater-*` workflow artifacts of the same run, built from the
tag's commit. Only that run's jobs can write those; the draft release's files are not read. The
build uses no cache, so nothing stored by another run goes into it. Only an admin can push a `v*`
tag. What nothing checks is the build itself: a bad commit, dependency or build tool inside the tag
is signed like any other, so approve only a tag you made from a commit you know. **Never approve a
run for the old `v0.1.0` tag:** a tag's run uses that tag's own workflow and scripts, so it would run
v0.1.0's code beside the keys, with none of the checks above. The same
job also builds the verifier, on the machine that is then given the private keys. The signing script
runs it after deleting the key files, but a hostile dependency could still read them from another
process there.

The updater bundles and `.sig` files go only to the bucket. The GitHub release carries just the
installers people download (`.dmg`, `-setup.exe`, `.msi`, `.deb`, `.rpm`, `.AppImage`): the
`trim-release` job deletes anything else from the draft.

Before approving that deployment, know that:

- **Approving it ships the update.** Every installed copy sees `latest.json` within minutes,
  even though the GitHub release is still a draft. Check the draft first and approve only when
  you mean to release. The first release with the printer list's keys is the exception (§ 6 above).
- **An older update can still be served.** Whoever controls the bucket or a copy's connection can
  hold it back, or offer any version ever signed that is newer than the one it runs.

`TAURI_SIGNING_PRIVATE_KEY` is a repository secret, so any run of the release workflow, on any branch,
can use it. That is not enough to update anyone: the other three signatures need the environment.

## Apple

Needs the Apple Developer Program membership (its Account Holder) and a "Developer ID Application"
certificate. `scripts/apple-signing-setup.sh` makes the key, packs the certificate and sets the six
secrets; it needs no Mac.

1. `scripts/apple-signing-setup.sh` makes the request file.
2. https://developer.apple.com/account/resources/certificates/add: Developer ID Application, "G2
   Sub-CA", upload the request, download the `.cer`.
3. https://account.apple.com, Sign-In and Security, App-Specific Passwords: make one. Changing the
   Apple account password cancels it.
4. `scripts/apple-signing-setup.sh <file>.cer` asks for the Apple account email and that password.

The secrets are `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`,
`APPLE_ID`, `APPLE_PASSWORD` and `APPLE_TEAM_ID`. The certificate has an end date, which the script
prints; renew it before then.

The first three sign the `.dmg`; the last three also notarize it. Without all of them the
`.dmg` is unsigned and Gatekeeper blocks it.

## Windows: Azure Artifact (Trusted) Signing

Create an Artifact Signing account and a certificate profile in the Azure portal, complete
identity validation, then register an app (service principal) with the "Artifact Signing
Certificate Profile Signer" role on the account.

```sh
gh secret set AZURE_TENANT_ID -R $R
gh secret set AZURE_CLIENT_ID -R $R
gh secret set AZURE_CLIENT_SECRET -R $R
gh secret set AZURE_SIGNING_ENDPOINT -R $R   # e.g. https://wus2.codesigning.azure.net
gh secret set AZURE_SIGNING_ACCOUNT -R $R    # the account name
gh secret set AZURE_SIGNING_PROFILE -R $R    # the certificate profile name
```

With all six set, the Windows job installs `artifact-signing-cli` and Tauri signs the `.msi`
and `.exe` through it (`bundle.windows.signCommand`). Without them they are unsigned and
SmartScreen warns.
