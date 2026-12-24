# Release-list signature fixtures

Copied unchanged from `tests/fixtures/release_signing/` in the HelixScreen repository, where its
own verifier is tested against the same files. The keys are throwaway ones whose secret halves were
deleted after signing; that folder's README says how each file was made.

- `manifest.json`: signed for the dev channel by `test` (`good.*`), by `other`, and by `test` with
  a legacy minisign signature (`legacy.*`)
- `beta_manifest.*`, `stable_manifest.*`: signed by `channels`, each for its own channel

`published_stable.json*` is the v1.1.5 stable list as releases.helixscreen.org serves it, signed
with HelixScreen's real release keys. It holds the keys in `src/keys.rs` to the ones in use.

`release-minisign-dev.pub` is HelixScreen's `.github/release-minisign-dev.pub`, unchanged: no
published list is signed with the dev key, so this file is what holds the compiled one.
