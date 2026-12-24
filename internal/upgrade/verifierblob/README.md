The Go releases up to 0.10 embedded the gzip-compressed ytrack-verify helper
from here (`-tags verifierblob`), one per platform. Nothing writes it now: the
upgrade suite (test/upgrade) overlays its own.
