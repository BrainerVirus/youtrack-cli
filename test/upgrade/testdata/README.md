# Fixtures of the signature tests (`rust/src/upgrade/verifier.rs`)

`release/`: `good.txt` and `good.json` are the checksums file and the Sigstore bundle of the real
v0.10.1 release. The other files are copies with one thing changed, named after it, and
`other-signer.json` is a genuine signature of `other.txt` by another project's workflow.

`tuf/`: Sigstore's TUF repository (https://tuf-repo-cdn.sigstore.dev) as it was on 2026-12-24, with
the names it serves. The tests run at that day's time, so its expiry does not matter. The chain
starts at `rust/assets/sigstore-tuf-root.json` (version 16); there was no version 17. After that
file is replaced by a newer root, fetch these again and set `TAKEN` in the tests.
