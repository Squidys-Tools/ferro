#!/usr/bin/env python3

import tempfile
import unittest
from pathlib import Path
from unittest import mock

import generate_licenses as licenses


class LicenseExpressionTests(unittest.TestCase):
    def test_parses_spdx_and_legacy_cargo_operators(self):
        self.assertEqual(
            licenses.parse_license_ids("(MIT OR Apache-2.0) AND Unicode-3.0"),
            ["MIT", "Apache-2.0", "Unicode-3.0"],
        )
        self.assertEqual(licenses.parse_license_ids("MIT/Apache-2.0"), ["MIT", "Apache-2.0"])
        self.assertEqual(licenses.parse_license_ids("Apache-2.0 / MIT"), ["Apache-2.0", "MIT"])

    def test_plain_allowed_license_passes(self):
        self.assertEqual(licenses.validate_license_ids("MIT"), ["MIT"])

    def test_plain_disallowed_license_is_rejected(self):
        with self.assertRaises(licenses.LicenseError):
            licenses.validate_license_ids("LicenseRef-Proprietary")

    def test_or_passes_when_one_side_is_allowed(self):
        self.assertEqual(licenses.validate_license_ids("MIT OR LicenseRef-Proprietary"), ["MIT"])

    def test_and_fails_when_one_side_is_disallowed(self):
        with self.assertRaises(licenses.LicenseError):
            licenses.validate_license_ids("MIT AND LicenseRef-Proprietary")

    def test_with_is_a_single_term_and_rejected_alone(self):
        expression = "GPL-2.0 WITH Classpath-exception-2.0"
        self.assertEqual(licenses.parse_license_ids(expression), [expression])
        with self.assertRaises(licenses.LicenseError):
            licenses.validate_license_ids(expression)

    def test_malformed_terms_fail_closed_even_inside_or(self):
        for expression in (
            "MIT OR GPL-2.0++",
            "MIT OR MIT+foo",
            "MIT OR LicenseRef-",
            "MIT OR DocumentRef-x:LicenseRef-",
            "MIT OR GPL-2.0 WITH Classpath-exception-2.0+",
            "MIT OR GPL-2.0 WITH LicenseRef-",
        ):
            with self.subTest(expression=expression):
                with self.assertRaises(licenses.LicenseError):
                    licenses.validate_license_ids(expression)

    def test_well_formed_plus_and_refs_parse(self):
        self.assertEqual(licenses.parse_license_ids("GPL-2.0+ OR MIT"), ["GPL-2.0+", "MIT"])
        self.assertEqual(
            licenses.validate_license_ids("LicenseRef-Custom OR MIT"), ["MIT"]
        )

    def test_with_inside_or_passes_when_another_side_is_allowed(self):
        self.assertEqual(
            licenses.validate_license_ids("MIT OR GPL-2.0 WITH Classpath-exception-2.0"),
            ["MIT"],
        )
        self.assertEqual(
            licenses.validate_license_ids("Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT"),
            ["Apache-2.0", "MIT"],
        )

    def test_with_term_can_be_allowed_as_an_exact_combination(self):
        expression = "GPL-2.0 WITH Classpath-exception-2.0"
        with mock.patch.dict(
            licenses.STANDARD_LICENSES,
            {expression: "GPL-2.0-with-classpath-exception.txt"},
        ):
            self.assertEqual(licenses.validate_license_ids(expression), [expression])

    def test_nested_parentheses_group_operands(self):
        self.assertEqual(
            licenses.validate_license_ids(
                "((MIT OR LicenseRef-Proprietary) AND (Apache-2.0 OR Unicode-3.0))"
            ),
            ["MIT", "Apache-2.0", "Unicode-3.0"],
        )

    def test_and_binds_tighter_than_or(self):
        self.assertEqual(
            licenses.validate_license_ids("Apache-2.0 OR MIT AND LicenseRef-Proprietary"),
            ["Apache-2.0"],
        )


class CargoSelectionTests(unittest.TestCase):
    def test_cargo_tree_excludes_proc_macro_crates(self):
        with mock.patch.object(licenses, "run_checked", return_value="") as run:
            licenses.cargo_tree_output(Path.cwd())
        args = run.call_args[0][0]
        self.assertEqual(args[args.index("-e") + 1], "normal,no-proc-macro")

    def test_cargo_tree_parser_accepts_annotations_and_local_paths(self):
        tree = """ferro-cli v0.1.0 (C:\\repo\\crates\\cli)
anyhow v1.0.105
clap_derive v4.6.9 (proc-macro)
windows-sys v0.61.2 (*)
"""
        self.assertEqual(
            licenses.parse_cargo_tree_packages(tree),
            {("ferro-cli", "0.1.0"), ("anyhow", "1.0.105"), ("clap_derive", "4.6.9"), ("windows-sys", "0.61.2")},
        )

    def test_selection_keeps_only_external_packages_present_in_normal_tree(self):
        metadata = {
            "workspace_members": ["path+file:///repo/crates/cli#ferro-cli@0.1.0"],
            "packages": [
                {"id": "path+file:///repo/crates/cli#ferro-cli@0.1.0", "name": "ferro-cli", "version": "0.1.0", "source": None},
                {"id": "registry+https://example#anyhow@1.0.105", "name": "anyhow", "version": "1.0.105", "source": "registry+https://example"},
                {"id": "registry+https://example#embed-resource@3.0.6", "name": "embed-resource", "version": "3.0.6", "source": "registry+https://example"},
                {"id": "registry+https://example#hyper-rustls@0.27.10", "name": "hyper-rustls", "version": "0.27.10", "source": "registry+https://example"},
                {"id": "path+file:///vendor/helper#helper@0.2.0", "name": "helper", "version": "0.2.0", "source": None},
            ],
        }
        selected = licenses.select_external_packages(
            metadata,
            {("ferro-cli", "0.1.0"), ("anyhow", "1.0.105"), ("helper", "0.2.0")},
        )
        self.assertEqual([package["name"] for package in selected], ["anyhow", "helper"])


class LicenseFileTests(unittest.TestCase):
    def package(self, source_dir, license_expression="MIT", authors=None):
        return {
            "name": "demo-crate",
            "version": "1.2.3",
            "license": license_expression,
            "authors": authors if authors is not None else ["Ada Lovelace <ada@example.test>"],
            "manifest_path": str(source_dir / "Cargo.toml"),
        }

    def test_package_section_copies_license_files_and_notices(self):
        with tempfile.TemporaryDirectory() as temp:
            source_dir = Path(temp)
            (source_dir / "Cargo.toml").write_text("", encoding="utf-8")
            (source_dir / "LICENSE-MIT").write_text("MIT text\nCopyright demo\n", encoding="utf-8")
            (source_dir / "NOTICE").write_text("notice text\n", encoding="utf-8")
            section = licenses.package_section(self.package(source_dir), licenses.license_files_for(self.package(source_dir)))
        self.assertIn("demo-crate 1.2.3", section)
        self.assertIn("Copyright/authors: Ada Lovelace <ada@example.test>", section)
        self.assertIn("--- LICENSE-MIT ---", section)
        self.assertIn("MIT text\nCopyright demo", section)
        self.assertIn("--- NOTICE ---", section)
        self.assertIn("notice text", section)

    def test_missing_license_file_uses_standard_text_with_authors_as_copyright(self):
        with tempfile.TemporaryDirectory() as temp:
            source_dir = Path(temp)
            (source_dir / "Cargo.toml").write_text("", encoding="utf-8")
            section = licenses.package_section(self.package(source_dir), [])
        self.assertIn("The crate source did not ship a licence file", section)
        self.assertIn("Copyright (c) Ada Lovelace <ada@example.test>", section)
        self.assertNotIn("<year> <copyright holders>", section)

    def test_generate_writes_each_fallback_standard_license_once(self):
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            source_dir = temp_path / "crate"
            source_dir.mkdir()
            (source_dir / "Cargo.toml").write_text("", encoding="utf-8")
            package = self.package(source_dir) | {"source": "registry+https://example"}
            metadata = {"packages": [package]}
            out_dir = temp_path / "licenses"
            with (
                mock.patch.object(licenses, "load_cargo_metadata", return_value=metadata),
                mock.patch.object(licenses, "cargo_tree_output", return_value="demo-crate v1.2.3\n"),
                mock.patch.object(licenses, "find_odin_root", return_value=temp_path),
                mock.patch.object(licenses, "infrastructure_sections", return_value="infrastructure\n"),
            ):
                licenses.generate(out_dir, root=temp_path)
            self.assertTrue((out_dir / "LICENSE-MIT.txt").is_file())
            aggregate = (out_dir / "THIRD-PARTY-LICENSES.txt").read_text(encoding="utf-8")
            self.assertIn("Copyright (c) Ada Lovelace <ada@example.test>", aggregate)
            self.assertIn("infrastructure", aggregate)

    def test_generate_fails_for_a_license_expression_it_cannot_satisfy(self):
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            source_dir = temp_path / "crate"
            source_dir.mkdir()
            (source_dir / "Cargo.toml").write_text("", encoding="utf-8")
            package = self.package(source_dir, "LicenseRef-Proprietary") | {"source": "registry+https://example"}
            metadata = {"packages": [package]}
            with (
                mock.patch.object(licenses, "load_cargo_metadata", return_value=metadata),
                mock.patch.object(licenses, "cargo_tree_output", return_value="demo-crate v1.2.3\n"),
                self.assertRaises(licenses.LicenseError),
            ):
                licenses.generate(temp_path / "licenses", root=temp_path)


class InfrastructureLicenseTests(unittest.TestCase):
    def test_runtime_notices_include_mingw_gcc_and_rust_standard_library(self):
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            (temp_path / "LICENSE").write_text("Odin license text\n", encoding="utf-8")
            sections = licenses.infrastructure_sections(temp_path, temp_path)
        self.assertIn("MinGW-w64 runtime and GCC runtime pieces", sections)
        self.assertIn("COPYING.MinGW-w64-runtime.txt", sections)
        self.assertIn("GCC Runtime Library Exception", sections)
        self.assertIn("Rust standard library and compiler runtime portions", sections)
        self.assertIn("Copyright (c) The Rust Project Developers", sections)
        self.assertIn("UNICODE LICENSE V3", sections)


class StbLicenseTests(unittest.TestCase):
    def test_extracts_stb_license_block(self):
        text = "header\n/*\n----\nThis software is available under 2 licenses\nlicense body\n*/\nrest\n"
        extracted = licenses.extract_stb_license(text)
        self.assertIn("license body", extracted)
        self.assertTrue(extracted.startswith("/*"))
        self.assertTrue(extracted.endswith("*/\n"))


if __name__ == "__main__":
    unittest.main()
