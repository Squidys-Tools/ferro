#!/usr/bin/env python3
"""Generate third-party licence inventories and notices for a ferro release."""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-gnu"
ROOT_PACKAGES = ("ferro-core", "ferro-ffi", "ferro-cli")
TEMPLATE_DIR = Path(__file__).resolve().parent / "license-templates"

STANDARD_LICENSES = {
    "0BSD": "0BSD.txt",
    "Apache-2.0": "Apache-2.0.txt",
    "BSD-3-Clause": "BSD-3-Clause.txt",
    "BSL-1.0": "BSL-1.0.txt",
    "CC0-1.0": "CC0-1.0.txt",
    "ISC": "ISC.txt",
    "MIT": "MIT.txt",
    "MIT-0": "MIT-0.txt",
    "Unicode-3.0": "Unicode-3.0.txt",
    "Unlicense": "Unlicense.txt",
    "Zlib": "Zlib.txt",
}

COPYRIGHT_PLACEHOLDERS = {
    "0BSD": ("YEAR by AUTHOR EMAIL",),
    "BSD-3-Clause": ("<year> <owner>",),
    "ISC": ("<year> <owner>",),
    "MIT": ("<year> <copyright holders>",),
    "MIT-0": ("<YEAR> <COPYRIGHT HOLDER>",),
}

LICENSE_FILE_PREFIXES = ("license", "licence", "copying", "notice", "copyright", "unlicense")


class LicenseError(RuntimeError):
    pass


def run_checked(args, cwd):
    result = subprocess.run(
        args,
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if result.returncode != 0:
        command = " ".join(str(a) for a in args)
        raise LicenseError(f"{command} failed:\n{result.stderr.strip()}")
    return result.stdout


def load_cargo_metadata(root):
    return json.loads(run_checked(["cargo", "metadata", "--format-version", "1", "--locked"], root))


def cargo_tree_output(root):
    args = [
        "cargo",
        "tree",
        "--locked",
        "--target",
        TARGET,
        "-e",
        "normal,no-proc-macro",
        "--prefix",
        "none",
        "--format",
        "{p}",
    ]
    for package in ROOT_PACKAGES:
        args.extend(["-p", package])
    return run_checked(args, root)


def parse_cargo_tree_packages(text):
    packages = set()
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        match = re.match(r"^(\S+)\s+v(\S+)", line)
        if not match:
            raise LicenseError(f"could not parse cargo tree line: {line}")
        packages.add((match.group(1), match.group(2)))
    return packages


def select_external_packages(metadata, tree_packages):
    external = {}
    local = set()
    workspace_ids = set(metadata.get("workspace_members", []))
    for package in metadata["packages"]:
        key = (package["name"], package["version"])
        is_workspace_package = package.get("id") in workspace_ids if workspace_ids else not package.get("source")
        if is_workspace_package:
            local.add(key)
            continue
        if key in external:
            raise LicenseError(f"ambiguous package in cargo metadata: {key[0]} {key[1]}")
        external[key] = package
    unknown = sorted(tree_packages - set(external) - local)
    if unknown:
        names = ", ".join(f"{name} {version}" for name, version in unknown)
        raise LicenseError(f"cargo tree packages missing from cargo metadata: {names}")
    return sorted(
        (external[key] for key in tree_packages if key in external),
        key=lambda package: (package["name"].lower(), package["version"]),
    )


def lex_license_expression(expression):
    spaced = expression.replace("(", " ( ").replace(")", " ) ").replace("/", " / ")
    tokens = []
    for raw in spaced.split():
        upper = raw.upper()
        if raw in ("(", ")", "/") or upper in ("AND", "OR", "WITH"):
            tokens.append(upper if upper in ("AND", "OR", "WITH") else raw)
        elif re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9.+-]*", raw):
            tokens.append(raw)
        else:
            raise LicenseError(f"unsupported token {raw!r} in licence expression {expression!r}")
    return tokens


# SPDX idstrings: letters, digits, '.' and '-'. Licence ids may end in one '+';
# LicenseRef-/DocumentRef- need a non-empty suffix. Anything else fails closed,
# even inside an OR whose other side is allowed.
_IDSTRING = r"[A-Za-z0-9.\-]+"
_REF = rf"(?:DocumentRef-{_IDSTRING}:)?LicenseRef-{_IDSTRING}"
LICENSE_ID_RE = re.compile(rf"(?!(?:DocumentRef|LicenseRef)-?$)(?:{_REF}|(?!(?:DocumentRef|LicenseRef)-){_IDSTRING}\+?)")
EXCEPTION_ID_RE = re.compile(rf"(?:{_REF}|(?!(?:DocumentRef|LicenseRef)-){_IDSTRING})")


def parse_license_expression(expression):
    tokens = lex_license_expression(expression)
    if not tokens:
        raise LicenseError("empty licence expression")
    position = 0

    def peek():
        return tokens[position] if position < len(tokens) else None

    def take(expected=None):
        nonlocal position
        token = peek()
        if token is None or (expected is not None and token != expected):
            wanted = expected or "token"
            raise LicenseError(f"invalid licence expression {expression!r}: expected {wanted}")
        position += 1
        return token

    def is_license_token(token):
        return token not in ("(", ")", "/", "AND", "OR", "WITH", None)

    def primary():
        if peek() == "(":
            take("(")
            node = or_expression()
            take(")")
            return node
        token = take()
        if not is_license_token(token) or not LICENSE_ID_RE.fullmatch(token):
            raise LicenseError(f"invalid licence expression {expression!r}: expected a licence id")
        exception = None
        if peek() == "WITH":
            take("WITH")
            exception = take()
            if not is_license_token(exception) or not EXCEPTION_ID_RE.fullmatch(exception):
                raise LicenseError(
                    f"invalid licence expression {expression!r}: expected a licence exception id"
                )
        return ("term", token, exception)

    def and_expression():
        nodes = [primary()]
        while peek() == "AND":
            take("AND")
            nodes.append(primary())
        return nodes[0] if len(nodes) == 1 else ("and", tuple(nodes))

    def or_expression():
        nodes = [and_expression()]
        while peek() in ("OR", "/"):
            take()
            nodes.append(and_expression())
        return nodes[0] if len(nodes) == 1 else ("or", tuple(nodes))

    node = or_expression()
    if position != len(tokens):
        raise LicenseError(f"invalid licence expression {expression!r}: trailing tokens")
    return node


def license_term_label(license_id, exception=None):
    return license_id if exception is None else f"{license_id} WITH {exception}"


def license_term_allowed(license_id, exception=None):
    return license_term_label(license_id, exception) in STANDARD_LICENSES


def flatten_license_term_labels(node):
    kind = node[0]
    if kind == "term":
        return [license_term_label(node[1], node[2])]
    labels = []
    for child in node[1]:
        labels.extend(flatten_license_term_labels(child))
    return labels


def parse_license_ids(expression):
    return list(dict.fromkeys(flatten_license_term_labels(parse_license_expression(expression))))


def evaluate_license_expression(node):
    kind = node[0]
    if kind == "term":
        license_id, exception = node[1], node[2]
        label = license_term_label(license_id, exception)
        return (license_term_allowed(license_id, exception), [label])

    results = [evaluate_license_expression(child) for child in node[1]]
    if kind == "and":
        if not all(passed for passed, _ in results):
            return (False, [])
    else:
        results = [result for result in results if result[0]]
        if not results:
            return (False, [])

    ids = []
    for _, child_ids in results:
        for license_id in child_ids:
            if license_id not in ids:
                ids.append(license_id)
    return (True, ids)


def license_expression_terms(node):
    if node[0] == "term":
        return [node]
    terms = []
    for child in node[1]:
        terms.extend(license_expression_terms(child))
    return terms


def validate_license_ids(expression):
    node = parse_license_expression(expression)
    passed, ids = evaluate_license_expression(node)
    if not passed:
        unsupported = sorted(
            {
                license_term_label(child[1], child[2])
                for child in license_expression_terms(node)
                if not license_term_allowed(child[1], child[2])
            }
        )
        detail = f": {', '.join(unsupported)}" if unsupported else ""
        raise LicenseError(f"licence expression {expression!r} uses unsupported licence ids{detail}")
    return ids


def normalized_text(path):
    text = path.read_text(encoding="utf-8", errors="replace")
    return text.replace("\r\n", "\n").replace("\r", "\n").strip() + "\n"


def license_files_for(package):
    source_dir = Path(package["manifest_path"]).parent
    files = sorted(
        (
            path
            for path in source_dir.iterdir()
            if path.is_file() and path.name.lower().startswith(LICENSE_FILE_PREFIXES)
        ),
        key=lambda path: path.name.lower(),
    )
    declared = package.get("license_file")
    if declared:
        declared_path = Path(declared)
        if not declared_path.is_absolute():
            declared_path = source_dir / declared_path
        if not declared_path.is_file():
            raise LicenseError(f"{package['name']} {package['version']} declares missing licence file {declared}")
        if declared_path not in files:
            files.append(declared_path)
    return files


def authors_text(package):
    authors = package.get("authors") or []
    return "; ".join(authors) if authors else "the package authors"


def standard_license_text(license_id, copyright_holder, template_dir=TEMPLATE_DIR):
    template = template_dir / STANDARD_LICENSES[license_id]
    if not template.is_file():
        raise LicenseError(f"missing standard licence template: {template}")
    text = normalized_text(template)
    for placeholder in COPYRIGHT_PLACEHOLDERS.get(license_id, ()):
        text = text.replace(placeholder, copyright_holder)
    return text


def package_section(package, files, template_dir=TEMPLATE_DIR):
    name = package["name"]
    version = package["version"]
    expression = package.get("license") or ""
    authors = authors_text(package)
    lines = [
        "=" * 80,
        f"{name} {version}",
        f"License expression: {expression or 'not declared'}",
        f"Copyright/authors: {authors}",
        "",
    ]
    if files:
        for path in files:
            lines.extend([f"--- {path.name} ---", "", normalized_text(path)])
    else:
        ids = validate_license_ids(expression)
        lines.extend(
            [
                "The crate source did not ship a licence file. The standard text of its declared",
                "licence follows, with the copyright attribution taken from Cargo package metadata.",
                "",
            ]
        )
        for license_id in ids:
            lines.extend(
                [
                    f"--- {license_id} (standard text) ---",
                    "",
                    standard_license_text(license_id, authors, template_dir),
                ]
            )
    return "\n".join(line.rstrip() for line in lines).rstrip() + "\n"


def markdown_inventory(packages):
    lines = [
        "# Third-party Rust crates",
        "",
        "ferro's Rust binaries link the crates below. Licence texts and copyright notices are in `THIRD-PARTY-LICENSES.txt`.",
        "",
        "| Crate | Version | License |",
        "|---|---:|---|",
    ]
    for package in packages:
        license_expression = (package.get("license") or "not declared").replace("|", "\\|")
        lines.append(f"| {package['name']} | {package['version']} | {license_expression} |")
    lines.extend(
        [
            "",
            "## Other bundled assets",
            "",
            "- Hugeicons free stroke-rounded icon set, MIT License; the full license text is in `HUGEICONS-LICENSE.txt` and `THIRD-PARTY-LICENSES.txt`.",
            "- Odin runtime/core/vendor code, stb_truetype/stb_rect_pack, Rust standard library/compiler runtime portions, and MinGW-w64/GCC runtime pieces; notices are in `THIRD-PARTY-LICENSES.txt`.",
            "",
        ]
    )
    return "\n".join(lines)


def find_odin_root(odin_root=None):
    if odin_root:
        root = Path(odin_root)
    else:
        odin = shutil.which("odin")
        if not odin and os.environ.get("LOCALAPPDATA"):
            candidate = Path(os.environ["LOCALAPPDATA"]) / "Programs" / "odin" / "odin.exe"
            if candidate.is_file():
                odin = str(candidate)
        if not odin:
            raise LicenseError("could not find odin.exe to read the Odin licence")
        root = Path(run_checked([odin, "root"], ROOT).strip())
    if not root.is_dir():
        raise LicenseError(f"Odin root does not exist: {root}")
    return root


def extract_stb_license(header_text):
    marker = "This software is available under 2 licenses"
    middle = header_text.find(marker)
    if middle < 0:
        raise LicenseError("stb_truetype licence marker not found")
    start = header_text.rfind("/*", 0, middle)
    end = header_text.find("*/", middle)
    if start < 0 or end < 0:
        raise LicenseError("stb_truetype licence block not found")
    return header_text[start : end + 2].strip() + "\n"


def uses_stb_truetype(root):
    ui_dir = root / "ui"
    return any(
        "vendor:stb/truetype" in path.read_text(encoding="utf-8", errors="replace")
        for path in ui_dir.glob("*.odin")
    )


def infrastructure_sections(root, odin_root, template_dir=TEMPLATE_DIR):
    sections = []
    odin_license = odin_root / "LICENSE"
    if not odin_license.is_file():
        raise LicenseError(f"Odin licence file not found: {odin_license}")
    sections.append(
        "\n".join(
            [
                "=" * 80,
                "Odin runtime, core libraries, and vendor bindings",
                "License: Odin license",
                "",
                normalized_text(odin_license),
            ]
        )
    )

    if uses_stb_truetype(root):
        stb_header = odin_root / "vendor" / "stb" / "src" / "stb_truetype.h"
        if not stb_header.is_file():
            raise LicenseError(f"stb_truetype header not found: {stb_header}")
        sections.append(
            "\n".join(
                [
                    "=" * 80,
                    "stb_truetype and stb_rect_pack",
                    "License: MIT or public domain/Unlicense (at the recipient's choice)",
                    "Note: Odin's stb_truetype library embeds stb_rect_pack; both headers carry the",
                    "same licence text reproduced here.",
                    "",
                    extract_stb_license(normalized_text(stb_header)),
                ]
            )
        )

    hugeicons = root / "ui" / "assets" / "HUGEICONS-LICENSE.txt"
    if hugeicons.is_file():
        sections.append(
            "\n".join(
                [
                    "=" * 80,
                    "Hugeicons free stroke-rounded icon set",
                    "License: MIT",
                    "",
                    normalized_text(hugeicons),
                ]
            )
        )

    runtime = template_dir / "COPYING.MinGW-w64-runtime.txt"
    gcc_exception = template_dir / "COPYING.RUNTIME"
    gpl = template_dir / "GPL-3.0.txt"
    for path in (runtime, gcc_exception, gpl):
        if not path.is_file():
            raise LicenseError(f"missing runtime licence template: {path}")
    sections.append(
        "\n".join(
            [
                "=" * 80,
                "MinGW-w64 runtime and GCC runtime pieces",
                "",
                "The x86_64-pc-windows-gnu Rust toolchain statically links startup and runtime",
                "pieces from MinGW-w64 and GCC into ferro.exe and ferro.dll. The mingw-w64 project",
                "recommends copying its runtime notice file into binary distributions because some",
                "runtime parts require these notices. GCC runtime pieces are licensed under GPLv3",
                "together with the GCC Runtime Library Exception; both texts are reproduced here.",
                "",
                "--- COPYING.MinGW-w64-runtime.txt ---",
                "",
                normalized_text(runtime),
                "--- COPYING.RUNTIME ---",
                "",
                normalized_text(gcc_exception),
                "--- GPL-3.0.txt ---",
                "",
                normalized_text(gpl),
            ]
        )
    )

    sections.append(
        "\n".join(
            [
                "=" * 80,
                "Rust standard library and compiler runtime portions",
                "License: MIT OR Apache-2.0, with Unicode-licensed portions",
                "",
                "The Rust toolchain statically links portions of the Rust standard library and",
                "compiler runtime into ferro.exe and ferro.dll. Rust is licensed under MIT OR",
                "Apache-2.0; Unicode data and algorithms in the standard library carry the Unicode",
                "license. The relevant texts are reproduced here.",
                "",
                "--- MIT ---",
                "",
                standard_license_text("MIT", "The Rust Project Developers", template_dir),
                "--- Apache-2.0 ---",
                "",
                standard_license_text("Apache-2.0", "The Rust Project Developers", template_dir),
                "--- Unicode-3.0 ---",
                "",
                standard_license_text("Unicode-3.0", "Unicode, Inc.", template_dir),
            ]
        )
    )
    return "\n".join(section.rstrip() for section in sections).rstrip() + "\n"


def write_utf8(path, text):
    path.write_text(text, encoding="utf-8", newline="\n")


def generate(out_dir, root=ROOT, odin_root=None, template_dir=TEMPLATE_DIR):
    metadata = load_cargo_metadata(root)
    tree_packages = parse_cargo_tree_packages(cargo_tree_output(root))
    packages = select_external_packages(metadata, tree_packages)
    if not packages:
        raise LicenseError("no third-party Rust packages selected")

    out_dir.mkdir(parents=True, exist_ok=True)
    fallback_ids = set()
    sections = []
    for package in packages:
        expression = package.get("license") or ""
        if expression:
            ids = validate_license_ids(expression)
        else:
            ids = []
        files = license_files_for(package)
        if not files:
            if not ids:
                raise LicenseError(
                    f"{package['name']} {package['version']} has no licence file and no declared licence expression"
                )
            fallback_ids.update(ids)
        sections.append(package_section(package, files, template_dir))

    intro = "\n".join(
        [
            "Third-party licence notices for ferro",
            "",
            "This file is generated at release time. The Rust crate sections cover the external",
            f"normal dependencies resolved for {TARGET} when building ferro-core, ferro-ffi and",
            "ferro-cli; development-only and build-only dependencies are not included. Runtime,",
            "compiler, font and icon notices for the shipped executables follow the crate sections.",
            "",
        ]
    )
    aggregate = intro + "\n".join(section.rstrip() for section in sections).rstrip() + "\n\n"
    aggregate += infrastructure_sections(root, find_odin_root(odin_root), template_dir)
    write_utf8(out_dir / "THIRD-PARTY-LICENSES.txt", aggregate)
    write_utf8(out_dir / "THIRD-PARTY.md", markdown_inventory(packages))

    for license_id in sorted(fallback_ids):
        template = template_dir / STANDARD_LICENSES[license_id]
        shutil.copyfile(template, out_dir / f"LICENSE-{license_id}.txt")
    return packages


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", required=True, type=Path, help="release licences directory")
    parser.add_argument("--root", default=ROOT, type=Path, help="ferro repository root")
    parser.add_argument("--odin-root", type=Path, help="Odin installation root")
    args = parser.parse_args(argv)
    try:
        packages = generate(args.out, args.root, args.odin_root)
    except LicenseError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    print(f"wrote licence notices for {len(packages)} Rust crates to {args.out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
