#!/usr/bin/env python3
"""Write a deterministic release zip.

Usage: zip_release.py <output.zip> <srcpath[=arcpath]>...

Each source may be a directory (recursed) or a file. Without an explicit
=arcpath the source's own name is used at the zip root.

Determinism: entries are sorted by archive path bytes, every timestamp is
clamped to a fixed epoch (SOURCE_DATE_EPOCH if set, otherwise the zip minimum
1980-01-01), permissions are taken from the source files, and compression is
deflate level 9. No directory entries are emitted — only files — so nothing
depends on filesystem iteration order or umasks. Re-running on identical input
produces a byte-identical zip.
"""

import os
import sys
import zipfile

ZIP_EPOCH = (1980, 1, 1, 0, 0, 0)


def epoch():
    override = os.environ.get("SOURCE_DATE_EPOCH")
    if override:
        import datetime

        stamp = datetime.datetime.fromtimestamp(int(override), tz=datetime.timezone.utc)
        return (max(stamp.year, 1980), stamp.month, stamp.day, stamp.hour, stamp.minute, stamp.second)
    return ZIP_EPOCH


def collect(src: str, arc: str):
    """Yield (archive_path, filesystem_path) pairs, sorted and deduplicated."""
    entries = []
    if os.path.isfile(src) or os.path.islink(src):
        entries.append((arc, src))
    elif os.path.isdir(src):
        for root, dirs, files in os.walk(src):
            dirs.sort()
            # os.walk lists symlinked directories in dirs but never descends into
            # them (followlinks=False); archive them as symlinks instead of
            # silently dropping them.
            for name in list(dirs):
                full = os.path.join(root, name)
                if os.path.islink(full):
                    rel = os.path.relpath(full, src)
                    entries.append((arc + "/" + rel.replace(os.sep, "/"), full))
                    dirs.remove(name)
            for name in sorted(files):
                full = os.path.join(root, name)
                rel = os.path.relpath(full, src)
                entries.append((arc + "/" + rel.replace(os.sep, "/"), full))
    else:
        raise SystemExit(f"zip_release.py: error: no such source: {src}")
    return entries


def main():
    if len(sys.argv) < 3:
        print(__doc__, file=sys.stderr)
        return 1
    out = sys.argv[1]
    date = epoch()
    seen = {}

    for spec in sys.argv[2:]:
        if "=" in spec:
            src, arc = spec.rsplit("=", 1)
        else:
            src = spec
            arc = os.path.basename(src.rstrip("/"))
        for archive_path, full in collect(src, arc):
            if archive_path in seen:
                raise SystemExit(f"zip_release.py: error: duplicate archive entry: {archive_path}")
            seen[archive_path] = full

    count = 0
    with zipfile.ZipFile(out, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for archive_path in sorted(seen, key=lambda p: p.encode("utf-8")):
            full = seen[archive_path]
            mode = os.stat(full, follow_symlinks=False).st_mode & 0xFFFF
            info = zipfile.ZipInfo(filename=archive_path, date_time=date)
            info.create_system = 3  # unix, so external_attr carries the mode
            info.external_attr = mode << 16
            if os.path.islink(full):
                info.external_attr = 0o120777 << 16
                zf.writestr(info, os.readlink(full))
            else:
                with open(full, "rb") as handle:
                    zf.writestr(info, handle.read())
            count += 1
    print(f"zip_release.py: wrote {out} ({count} files)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
