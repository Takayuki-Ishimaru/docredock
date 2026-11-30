import contextlib
import hashlib
import importlib.util
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


HARNESS = Path(__file__).resolve().parent / "conversion-qa" / "run.py"
with patch.object(sys, "path", [str(HARNESS.parent), *sys.path]):
    spec = importlib.util.spec_from_file_location("conversion_qa", HARNESS)
    qa = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(qa)


FAKE_CLI = '''
import json
import os
import sys
from pathlib import Path

args = sys.argv[1:]
mode = os.environ.get("QA_TEST_OCR", "recorded")
with Path(os.environ["QA_TEST_CALLS"]).open("a", encoding="utf-8") as calls:
    calls.write(json.dumps({"args": args, "experimental": os.environ.get("DOCREDOCK_ENABLE_EXPERIMENTAL")}) + "\\n")
if args == ["doctor", "--json"]:
    print(json.dumps({"schema_version": "1", "capabilities": [{"id": "ocr-engine", "status": mode}]}))
    sys.exit(0)
assert args[0] == "export"
assert "--force" in args and "--quiet" in args
profile = args[args.index("--profile") + 1]
assert bool(os.environ.get("DOCREDOCK_ENABLE_EXPERIMENTAL")) == (profile == "roundtrip")
output = Path(args[args.index("--output") + 1])
if mode == "no-output":
    sys.exit(0)
ocr = args[args.index("--ocr") + 1] == "auto"
recorded = ocr and mode == "recorded"
text = "visible text \\u30c6\\u30b9\\u30c8\\n"
if recorded:
    text += "recognized words\\n"
output.write_text(text, encoding="utf-8")
if "--json" in args:
    diagnostics = [{"code": "RustOcrProjection"}] if recorded else []
    print(json.dumps({"schema": "docredock.export.v2", "results": [{"diagnostics": diagnostics}]}))
'''


class ConversionQaCliTests(unittest.TestCase):
    def run_fixture(self, *, direct, mode="recorded", pdf=False, require_ocr=False):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            binary = root / "fake executable"
            binary.write_text(FAKE_CLI, encoding="utf-8")
            binary.chmod(0o755)
            source = root / ("sample.pdf" if pdf else "sample.docx")
            source.write_bytes(b"synthetic source")
            expectations = source.with_suffix(".expectations.json")
            items = [{"id": "content", "severity": "guard", "type": "contains", "value": "テスト"}]
            items.append({"id": "ocr", "severity": "guard", "ocr": True,
                          "type": "contains", "value": "recognized words"})
            expectations.write_text(json.dumps({"items": items}), encoding="utf-8")
            calls = root / "calls.jsonl"
            out = root / "reports"
            if mode == "no-output":
                out.mkdir()
                (out / (source.stem + ".md")).write_text("stale テスト", encoding="utf-8")
            args = ["--file", str(source), "--out", str(out)]
            if direct:
                args += ["--cli", str(binary)]
            if require_ocr:
                args.append("--require-ocr")
            run_cmd = qa.run_cmd
            resolve_cli = qa.resolve_cli

            def run_fake(cmd, **kwargs):
                self.assertEqual(str(binary), cmd[0])
                # Run the same executable-script fixture through Python on Windows and POSIX.
                result = run_cmd([sys.executable, *cmd], **kwargs)
                result["command"] = cmd
                return result

            def resolve_for_fixture(cli, *, repo_root):
                self.assertEqual(repo_root, qa.REPO_ROOT)
                return binary if cli is None else resolve_cli(cli, repo_root=repo_root)

            env = {"QA_TEST_OCR": mode, "QA_TEST_CALLS": str(calls)}
            with patch.dict(os.environ, env), patch.object(qa, "run_cmd", side_effect=run_fake), \
                    patch.object(qa, "resolve_cli", side_effect=resolve_for_fixture) as resolver, \
                    contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()):
                status = qa.main(args)

            resolver.assert_called_once_with(str(binary) if direct else None, repo_root=qa.REPO_ROOT)
            report = json.loads((out / "report.json").read_text(encoding="utf-8"))
            invocations = [json.loads(line) for line in calls.read_text(encoding="utf-8").splitlines()]
            tool = report["tooling"]["cli"]
            self.assertEqual(tool["path"], str(binary))
            self.assertEqual(tool["source"], "--cli" if direct else "cargo build")
            self.assertEqual(tool["sha256"], hashlib.sha256(binary.read_bytes()).hexdigest())
            return status, report, invocations

    def test_supplied_cli_uses_same_profiles_and_repeats_and_records_ocr(self):
        status, report, calls = self.run_fixture(direct=True, pdf=True)
        self.assertEqual(status, 0)
        self.assertEqual(report["check_summary"]["guard"]["pass"], 2)
        self.assertTrue(all(info["deterministic"] for info in report["output_evidence"].values()))
        self.assertEqual(len(calls), 5)
        self.assertTrue(all(call["args"][0] == "export" and "--allow-pdf" in call["args"] for call in calls))
        self.assertEqual(sum(call["experimental"] == "1" for call in calls), 2)
        self.assertIn("--json", report["export"]["readable_ocr"]["command"])

    def test_missing_ocr_with_a_ready_engine_fails_the_guard(self):
        status, report, calls = self.run_fixture(direct=True, mode="ready")
        self.assertEqual(status, 1)
        self.assertEqual(report["check_summary"]["guard"]["fail"], 1)
        self.assertEqual(report["check_summary"]["guard"]["skipped"], 0)
        self.assertEqual(calls[-1]["args"], ["doctor", "--json"])

    def test_unavailable_ocr_preserves_the_environment_skip(self):
        status, report, _ = self.run_fixture(direct=True, mode="unavailable")
        self.assertEqual(status, 0)
        self.assertEqual(report["check_summary"]["guard"]["skipped"], 1)

    def test_require_ocr_fails_if_no_extraction_even_when_doctor_would_report_unavailable(self):
        status, report, calls = self.run_fixture(direct=True, mode="unavailable", require_ocr=True)
        self.assertEqual(status, 1)
        self.assertTrue(report["ocr_required"])
        self.assertEqual(report["check_summary"]["guard"]["fail"], 1)
        self.assertEqual(report["check_summary"]["guard"]["skipped"], 0)
        self.assertTrue(all(call["args"][0] == "export" for call in calls))

    def test_require_ocr_passes_with_recognized_fixture_content(self):
        status, report, calls = self.run_fixture(direct=True, require_ocr=True)
        self.assertEqual(status, 0)
        self.assertTrue(report["ocr_required"])
        self.assertEqual(report["check_summary"]["guard"]["pass"], 2)
        self.assertEqual(report["check_summary"]["guard"]["skipped"], 0)
        self.assertEqual(len(calls), 5)

    def test_default_resolves_the_built_cli_once_and_uses_the_native_export_contract(self):
        status, report, calls = self.run_fixture(direct=False)
        self.assertEqual(status, 0)
        self.assertEqual(report["check_summary"]["guard"]["pass"], 2)
        self.assertEqual([call["args"][0] for call in calls], ["export"] * 5)

    def test_unavailable_rust_cli_fails_before_processing(self):
        with patch.object(qa, "resolve_cli", side_effect=qa.CliResolutionError("Cargo failed")), \
                patch.object(qa, "process_target") as process, contextlib.redirect_stderr(io.StringIO()) as errors:
            self.assertEqual(qa.main(["--all"]), 2)
        process.assert_not_called()
        self.assertIn("Cargo failed", errors.getvalue())

    def test_supplied_cli_success_without_output_fails_the_gate(self):
        status, report, _ = self.run_fixture(direct=True, mode="no-output")
        self.assertEqual(status, 1)
        self.assertTrue(report["target_failed"])
        self.assertEqual(report["export"]["readable"]["returncode"], 0)
        self.assertEqual(report["export"]["readable"]["status"], "error")
        self.assertIsNone(report["output_evidence"]["readable"]["output_sha256"])

    def test_invalid_cli_fails_argument_validation(self):
        with tempfile.TemporaryDirectory() as directory, contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit) as error:
                qa.parse_args(["--all", "--cli", directory])
        self.assertEqual(error.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
