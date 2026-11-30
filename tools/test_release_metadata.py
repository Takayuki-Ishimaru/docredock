import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
import uuid
from pathlib import Path


GENERATOR = Path(__file__).with_name("generate-release-metadata.py")


class ReleaseMetadataTests(unittest.TestCase):
    def generate(self, root, source_args):
        subprocess.run(
            [sys.executable, str(GENERATOR), "--root", str(root), "--rid", "multi-platform",
             "--commit", "a" * 40, *source_args],
            check=True,
            capture_output=True,
            timeout=15,
        )
        sbom = root / "sbom.cdx.json"
        provenance = json.loads((root / "ARTIFACT-PROVENANCE.json").read_text(encoding="utf-8"))
        digest = hashlib.sha256(sbom.read_bytes()).hexdigest()
        self.assertEqual(digest, provenance["sbom"]["sha256"])
        self.assertIn(f"{digest}  sbom.cdx.json", (root / "BINARY-SHA256SUMS").read_text(encoding="utf-8").splitlines())
        return json.loads(sbom.read_text(encoding="utf-8"))

    def test_cargo_sbom_has_a_unique_cyclonedx_serial_for_attestation(self):
        with tempfile.TemporaryDirectory() as temporary:
            work = Path(temporary)
            lock = work / "Cargo.lock"
            lock.write_text("version = 4\n", encoding="utf-8")
            root = work / "artifacts"
            root.mkdir()
            (root / "archive.tar.gz").write_bytes(b"example archive")
            first = self.generate(root, ["--cargo-lock", str(lock)])
            second = self.generate(root, ["--cargo-lock", str(lock)])
            for sbom in (first, second):
                self.assertEqual("CycloneDX", sbom["bomFormat"])
                self.assertEqual("1.6", sbom["specVersion"])
                self.assertEqual(sbom["serialNumber"], uuid.UUID(sbom["serialNumber"]).urn)
                self.assertEqual(4, uuid.UUID(sbom["serialNumber"]).version)
            self.assertNotEqual(first["serialNumber"], second["serialNumber"])

    def test_preserves_serial_number_from_an_existing_sbom(self):
        with tempfile.TemporaryDirectory() as temporary:
            work = Path(temporary)
            root = work / "artifacts"
            root.mkdir()
            source = work / "source.json"
            serial = "urn:uuid:11111111-2222-4333-8444-555555555555"
            source.write_text(json.dumps({
                "bomFormat": "CycloneDX", "specVersion": "1.6", "version": 1, "serialNumber": serial,
            }), encoding="utf-8")
            sbom = self.generate(root, ["--source-sbom", str(source)])
            self.assertEqual(serial, sbom["serialNumber"])


if __name__ == "__main__":
    unittest.main()
