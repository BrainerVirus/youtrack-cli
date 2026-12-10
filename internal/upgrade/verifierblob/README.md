`make verifier-blobs` (or `make verifier-blob` for the host platform) writes
the gzip-compressed ytrack-verify helper here, one per release platform, and
release builds (`-tags verifierblob`) embed it. Generated, not committed.
