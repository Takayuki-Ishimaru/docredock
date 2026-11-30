import importlib.util
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("quality", Path(__file__).with_name("v023_quality_score.py"))
quality = importlib.util.module_from_spec(SPEC)
assert SPEC and SPEC.loader
SPEC.loader.exec_module(quality)
sys.path.insert(0, str(Path(__file__).parent))
SMOKE_SPEC = importlib.util.spec_from_file_location("release_smoke", Path(__file__).with_name("release-smoke-test.py"))
release_smoke = importlib.util.module_from_spec(SMOKE_SPEC)
assert SMOKE_SPEC and SMOKE_SPEC.loader
SMOKE_SPEC.loader.exec_module(release_smoke)


class PackagedMarkdownLinkTests(unittest.TestCase):
    def test_literal_examples_are_not_checked_as_file_links(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "guide.md").write_text(
                "`[a](b)` and `![alt](image.png)`\n"
                "``a ` character and [x](y)``\n"
                "```markdown\n[example](missing.md)\n```\n"
                r"\[escaped\](missing.md)" + "\n[real](target.txt)\n",
                encoding="utf-8")
            (root / "target.txt").write_text("target", encoding="utf-8")
            release_smoke.verify_local_markdown_links(root)

    def test_real_missing_link_after_code_example_is_still_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "guide.md").write_text(
                "`[example](ignored.md)`\n[real](missing.md)\n",
                encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "broken packaged Markdown link.*missing.md"):
                release_smoke.verify_local_markdown_links(root)

    def test_real_links_cannot_escape_the_package(self):
        for target in ("../outside.txt", "file:///tmp/outside.txt"):
            with self.subTest(target=target), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                (root / "guide.md").write_text(
                    f"`[example](ignored.md)`\n[real]({target})\n",
                    encoding="utf-8")
                with self.assertRaisesRegex(RuntimeError, "escapes package root|file URI"):
                    release_smoke.verify_local_markdown_links(root)

    def test_linux_gui_pid_uses_status_and_confirms_wrapper_ancestry(self):
        from unittest.mock import patch

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for pid, parent in ((3, 1), (58, 3), (59, 3), (60, 58), (61, 1)):
                directory = root / str(pid)
                directory.mkdir()
                (directory / "status").write_text(f"Name:\ttest\nPPid:\t{parent}\n", encoding="utf-8")
            expected = "/staged/DocRedock"
            actual = {"/proc/60/exe": expected, "/proc/61/exe": expected}
            with patch.object(release_smoke, "Path", return_value=root), patch.object(
                release_smoke.os.path, "realpath", side_effect=lambda path: actual.get(path, path)
            ):
                self.assertEqual(60, release_smoke.linux_gui_pid(3, expected))
                self.assertIsNone(release_smoke.linux_gui_pid(59, expected))


class QualityScoreTests(unittest.TestCase):
    def test_doctor_schema_accepts_actual_partial_capability_report_and_rejects_invalid_variants(self):
        required = ["docx-readable", "xlsx-readable", "pptx-readable", "pdf-text", "ocr-engine", "ocr-jpn", "ocr-eng", "ocr-native", "pdf-rasterizer", "mermaid-render"]
        good = {"schema_version": "1", "capabilities": [{"id": name, "status": "partial" if name == "ocr-native" else "ready"} for name in required]}
        class Result:
            def __init__(self, stdout): self.stdout = stdout; self.returncode = 0
        original = release_smoke.invoke
        try:
            def fake_invoke(_cli, arguments, **_kwargs):
                return Result(json.dumps(good) if arguments == ["doctor", "--json"] else "help")
            release_smoke.invoke = fake_invoke
            self.assertEqual("passed", release_smoke.exercise_capability_ux(Path("doctor")))
            for mutation in (
                lambda value: value.pop("schema_version"),
                lambda value: value["capabilities"].pop(),
                lambda value: value["capabilities"].append(dict(value["capabilities"][0])),
                lambda value: value["capabilities"][0].update(status="broken"),
            ):
                with self.subTest(mutation=mutation):
                    invalid = json.loads(json.dumps(good)); mutation(invalid)
                    release_smoke.invoke = lambda _cli, arguments, **_kwargs: Result(json.dumps(invalid) if arguments == ["doctor", "--json"] else "help")
                    with self.assertRaises(RuntimeError): release_smoke.exercise_capability_ux(Path("doctor"))
        finally:
            release_smoke.invoke = original

    def test_rust_distribution_requires_marker_and_rejects_retired_runtime(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            marker = root / ".docredock-runtime"
            for contents in (None, b"dotnet\n", b"rust", b"rust\r\n"):
                if contents is not None:
                    marker.write_bytes(contents)
                with self.assertRaisesRegex(RuntimeError, "invalid Rust runtime marker"):
                    release_smoke.inspect_distribution(root, require_checksum=False)
            marker.write_bytes(b"rust\n")
            self.assertIsNone(release_smoke.inspect_distribution(root, require_checksum=False))
            embedded = root / "DocRedock.app" / "Contents" / "MacOS"
            embedded.mkdir(parents=True)
            for name in ("docredock_native.dll", "libdocredock_native.dylib", "libdocredock_native.so",
                         "windows-ocr.ps1", "vision-ocr.swift"):
                member = embedded / name
                member.touch()
                with self.assertRaisesRegex(RuntimeError, "retired runtime file"):
                    release_smoke.inspect_distribution(root, require_checksum=False)
                member.unlink()

    @unittest.skipUnless(sys.platform.startswith("linux"), "GNU Linux installer")
    def test_linux_rust_installer_upgrades_an_old_managed_prefix(self):
        with tempfile.TemporaryDirectory() as temporary:
            work = Path(temporary)
            package = work / "package"
            package.mkdir()
            tools = Path(__file__).resolve().parent
            for name in ("install", "uninstall"):
                shutil.copyfile(tools / f"linux-{name}.sh", package / f"{name}.sh")
            for binary in ("DocRedock", "DocRedock.Cli"):
                (package / binary).write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            prefix = work / "install prefix"
            install = ["sh", str(package / "install.sh"), "--prefix", str(prefix)]

            refusal = subprocess.run(install, capture_output=True, timeout=15)
            self.assertEqual(refusal.returncode, 2, refusal.stderr)
            self.assertFalse(prefix.exists())
            (package / ".docredock-runtime").write_bytes(b"rust\n")
            app = prefix / "lib" / "docredock"
            app.mkdir(parents=True)
            (app / ".docredock-managed").write_bytes(b"DocRedock-managed-install-v1\n")
            (app / "libdocredock_native.so").write_bytes(b"obsolete native shim")
            subprocess.run(install, check=True, capture_output=True, timeout=15)
            self.assertFalse((app / "libdocredock_native.so").exists())
            self.assertEqual((app / ".docredock-runtime").read_bytes(), b"rust\n")
            subprocess.run([str(prefix / "bin" / "docredock")], check=True, timeout=15)
            subprocess.run(["sh", str(app / "uninstall.sh"), "--prefix", str(prefix)],
                           check=True, capture_output=True, timeout=15)
            self.assertFalse(app.exists())

    def write_report(self, root, extension, skipped=False):
        directory = root / extension[1:]
        directory.mkdir()
        (directory / "report.json").write_text(json.dumps({"target_path": "fixture" + extension, "checks": [{"id": extension, "pass": not skipped, "skipped": skipped}]}), encoding="utf-8")

    def smoke(self, path, rid, *, status="passed", checksum=True, table=True):
        cases = [{"kind": "table", "fixture": "simple-table", "status": "pass", "critical": True},
                 {"kind": "diagram", "fixture": "flow", "status": "pass", "critical": True},
                 {"kind": "bounded", "fixture": "dense", "status": "pass", "critical": True},
                 {"kind": "diagnostic", "fixture": "invariant", "status": "pass", "critical": True}]
        for case in cases:
            case.update({"command": ["export"], "fixture_sha256": "b" * 64, "output_sha256": "c" * 64,
                         "exit_code": 0, "diagnostics": [], "assertions": ["contract"]})
        if not table: cases[0]["status"] = "fail"
        document = {"rid": rid, "version": "0.3.10", "product_source_commit": "a" * 40, "status": status, "distribution_kind": "extracted-package", "package_checksum_sha256": "a" * 64,
                                    "doctor_capability_status": "passed", "pdf_semantic_cases": cases,
                                    "visual_semantics": {"determinism_failures": [], "relation_assertions": [{"status": "passed", "operation": "endpoint-gap", "expected_relations": [["START", "END", "directed", None]], "deterministic": True}]}}
        if not checksum:
            document["package_checksum_sha256"] = "tampered"
        path.write_text(json.dumps(document), encoding="utf-8")

    def test_exact_package_checks_reject_wrong_duplicate_and_stale_evidence(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            record = root / "smoke.json"
            output = root / "result.json"
            tools = Path(__file__).resolve().parent
            for script, mode in (("v023_quality_score.py", ["--smoke-only"]), ("v023_semantic_quality.py", [])):
                for name, rid, commit, copies, expected in (
                    ("valid", "linux-x64", "a" * 40, 1, 0),
                    ("wrong", "win-x64", "a" * 40, 1, 1),
                    ("duplicate", "linux-x64", "a" * 40, 2, 1),
                    ("stale", "linux-x64", "b" * 40, 1, 1),
                    ("missing", "linux-x64", "a" * 40, 0, 2),
                ):
                    with self.subTest(script=script, case=name):
                        self.smoke(record, rid)
                        document = json.loads(record.read_text(encoding="utf-8"))
                        document.update(runtime="rust", product_source_commit=commit)
                        record.write_text(json.dumps(document), encoding="utf-8")
                        command = [
                            sys.executable, str(tools / script), *mode, "--expected-rid", "linux-x64",
                            "--expected-version", "0.3.10", "--expected-commit", "a" * 40,
                            "--expected-runtime", "rust", "--output", str(output),
                            *(["--smoke-evidence", str(record)] * copies),
                        ]
                        result = subprocess.run(command, capture_output=True, timeout=10)
                        self.assertEqual(expected, result.returncode, result.stderr)

    def test_standalone_conversion_gate_preserves_required_formats(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            script = Path(__file__).with_name("v023_quality_score.py")
            output = root / "result.json"
            command = [sys.executable, str(script), "--conversion-only", "--conversion-root", str(root),
                       "--output", str(output)]
            for extension in (".docx", ".xlsx"):
                self.write_report(root, extension)
            result = subprocess.run(command, capture_output=True, timeout=10)
            self.assertEqual(1, result.returncode, result.stderr)
            self.write_report(root, ".pptx")
            result = subprocess.run(command, capture_output=True, timeout=10)
            self.assertEqual(0, result.returncode, result.stderr)

    def test_complete_evidence_passes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for ext in (".docx", ".xlsx", ".pptx"): self.write_report(root, ext)
            evidence = []
            for rid in quality.REQUIRED_RIDS:
                path = root / f"{rid}.json"; self.smoke(path, rid); evidence.append(path)
            result = quality.score(root, evidence)
            self.assertTrue(result["passed"])
            self.assertEqual(100, result["total"])

    def test_rust_release_requires_matching_runtime_version_and_commit(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for ext in (".docx", ".xlsx", ".pptx"):
                self.write_report(root, ext)
            evidence = []
            identity = {"runtime": "rust", "version": "0.4.2", "product_source_commit": "b" * 40}
            for rid in sorted(quality.REQUIRED_RIDS):
                path = root / f"{rid}.json"
                self.smoke(path, rid)
                document = json.loads(path.read_text(encoding="utf-8"))
                document.update(identity)
                path.write_text(json.dumps(document), encoding="utf-8")
                evidence.append(path)

            expected = ("0.4.2", "b" * 40, "rust")
            self.assertTrue(quality.score(root, evidence, *expected)["passed"])
            for key, wrong in [("runtime", "dotnet"), ("version", "0.3.10"), ("product_source_commit", "a" * 40)]:
                with self.subTest(key=key):
                    document.update(identity)
                    document[key] = wrong
                    path.write_text(json.dumps(document), encoding="utf-8")
                    result = quality.score(root, evidence, *expected)
                    self.assertFalse(result["passed"])
                    self.assertTrue(result["critical_failures"])

    def test_skipped_or_missing_section_fails_closed(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            self.write_report(root, ".docx", skipped=True)
            result = quality.score(root, [])
            self.assertFalse(result["passed"])
            self.assertIn("office_readable_semantics", result["failed_sections"])

    def test_missing_rid_and_tampered_integrity_fail(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for ext in (".docx", ".xlsx", ".pptx"): self.write_report(root, ext)
            path = root / "one.json"; self.smoke(path, "win-x64", checksum=False)
            result = quality.score(root, [path])
            self.assertFalse(result["passed"])
            self.assertTrue(any("missing package smoke evidence" in x for x in result["critical_failures"]))
            self.assertFalse(result["sections"]["packaging_integrity"]["gate_passed"])

    def test_stale_version_is_a_critical_failure_even_when_counts_are_perfect(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for ext in (".docx", ".xlsx", ".pptx"): self.write_report(root, ext)
            evidence = []
            for rid in quality.REQUIRED_RIDS:
                path = root / f"{rid}.json"; self.smoke(path, rid)
                document = json.loads(path.read_text(encoding="utf-8")); document["version"] = "0.3.6"
                path.write_text(json.dumps(document), encoding="utf-8"); evidence.append(path)
            result = quality.score(root, evidence)
            self.assertFalse(result["passed"])
            self.assertTrue(any("stale or wrong" in item for item in result["critical_failures"]))

    def test_duplicate_rid_is_critical_even_with_another_complete_report(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for ext in (".docx", ".xlsx", ".pptx"): self.write_report(root, ext)
            first = root / "first.json"; second = root / "second.json"
            self.smoke(first, "win-x64"); self.smoke(second, "win-x64")
            result = quality.score(root, [first, second])
            self.assertFalse(result["passed"])
            self.assertTrue(any("duplicate smoke evidence" in item for item in result["critical_failures"]))

    def test_each_single_rid_evidence_mutation_fails_closed(self):
        """Every field guarded by smoke_sections must independently reject a release."""
        mutations = {
            "missing-kind": lambda d: d["pdf_semantic_cases"].pop(),
            "empty-relations": lambda d: d["visual_semantics"].update(relation_assertions=[]),
            "nondeterministic-relation": lambda d: d["visual_semantics"]["relation_assertions"][0].update(deterministic=False),
            "missing-determinism-field": lambda d: d["visual_semantics"].pop("determinism_failures"),
            "empty-hash": lambda d: d["pdf_semantic_cases"][0].update(fixture_sha256=""),
            "empty-command": lambda d: d["pdf_semantic_cases"][0].update(command=[]),
            "empty-assertions": lambda d: d["pdf_semantic_cases"][0].update(assertions=[]),
            "bad-exit": lambda d: d["pdf_semantic_cases"][0].update(exit_code=7),
            "different-commit": lambda d: d.update(product_source_commit="b" * 40),
        }
        for name, mutate in mutations.items():
            with self.subTest(name=name), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                for ext in (".docx", ".xlsx", ".pptx"): self.write_report(root, ext)
                evidence = []
                for rid in quality.REQUIRED_RIDS:
                    path = root / f"{rid}.json"; self.smoke(path, rid); evidence.append(path)
                document = json.loads(evidence[0].read_text(encoding="utf-8")); mutate(document)
                evidence[0].write_text(json.dumps(document), encoding="utf-8")
                self.assertFalse(quality.score(root, evidence)["passed"])

    def test_semantic_aggregate_requires_source_and_all_kinds_per_rid(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary); smoke = []
            for rid in quality.REQUIRED_RIDS:
                path = root / f"{rid}.json"; self.smoke(path, rid); smoke.append(path)
            # One RID drops a case; source evidence reports a failed bounded fixture.
            document = json.loads(smoke[0].read_text(encoding="utf-8")); document["pdf_semantic_cases"].pop()
            smoke[0].write_text(json.dumps(document), encoding="utf-8")
            source = root / "source.json"
            source.write_text(json.dumps({"status": "fail", "table_fixture": {"passed": True}, "dense_vector_fixture": {"passed": False}, "no_diagram_fixture": {"passed": True}}), encoding="utf-8")
            output = root / "aggregate.json"
            command = [sys.executable, "tools/v023_semantic_quality.py", "--source-evidence", str(source), "--output", str(output)]
            for path in smoke: command.extend(("--smoke-evidence", str(path)))
            result = subprocess.run(command, cwd=Path(__file__).parents[1], check=False)
            self.assertNotEqual(0, result.returncode)
            aggregate = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual("fail", aggregate["status"])
            self.assertTrue(any("missing semantic evidence" in item for item in aggregate["errors"]))
            self.assertIn("source semantic suite", " ".join(aggregate["errors"]))


if __name__ == "__main__":
    unittest.main()
