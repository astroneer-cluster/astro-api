"""Verify the public contract against v0.3.0 and responses from the mTLS fixtures."""

import copy
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

from jsonschema import Draft202012Validator, FormatChecker
import yaml


ROOT = Path(__file__).resolve().parents[1]
RELEASE = "f64b1f1844c09850b9ceb5ec8e34854d8bbe2106"
SCHEMA = "docs/openapi.yaml"
GRANTS = {
    "getCaller": "authenticated",
    "getServerStatus": "view",
    "listServerPlayers": "view",
    "listServerSaves": "view",
    "startServer": "operate",
    "stopServer": "operate",
    "submitServerAction": "operate",
    "getServerOperation": "view-and-owner",
    "getIpAcl": "operate",
    "addIpAclEntry": "operate",
    "removeIpAclEntry": "operate",
    "setIpAclMode": "operate",
}
SUBMISSIONS = {"startServer", "stopServer", "submitServerAction"}


def released():
    if len(sys.argv) > 1:
        return yaml.safe_load(Path(sys.argv[1]).read_text(encoding="utf-8"))
    source = subprocess.check_output(["git", "show", f"{RELEASE}:{SCHEMA}"], cwd=ROOT)
    return yaml.safe_load(source)


def unchanged(old, new, path):
    """Keep existing constraints. New properties on open objects may be optional."""
    if not isinstance(old, dict):
        if old != new:
            raise AssertionError(f"{path} changed")
        return
    if not isinstance(new, dict):
        raise AssertionError(f"{path} changed type")
    for key, value in old.items():
        if key in {"description", "summary", "example", "examples", "tags"}:
            continue
        if key not in new:
            raise AssertionError(f"{path}/{key} removed")
        if key == "oneOf" and path.startswith("/api/{server}/operations/{id}/"):
            # The optional provisioning result is outside the static contract.
            value, current = static_results(value), static_results(new[key])
        else:
            current = new[key]
        unchanged(value, current, f"{path}/{key}")
    if "properties" in old:
        if old.get("required", []) != new.get("required", []):
            raise AssertionError(f"{path} required fields changed")
        if old.get("additionalProperties") is False and old["properties"].keys() != new["properties"].keys():
            raise AssertionError(f"{path} closed object changed")
    for key in new.keys() - old.keys():
        if key in {"description", "summary", "example", "examples", "tags", "x-astro-grant"}:
            continue
        if path.endswith("/properties") or path.endswith("/responses") or path.endswith("/headers"):
            continue
        if "responses/" in path and key in {"headers", "content"}:
            # v0.3.0 described some existing headers and error bodies only in prose.
            continue
        if "/headers/" in path and key == "required" and new[key] is True:
            continue
        if path == "schemas/StatusError" and key == "additionalProperties" and new[key] is False:
            continue
        raise AssertionError(f"{path}/{key} added a constraint")


def static_results(variants):
    return [
        item for item in variants
        if item.get("$ref") != "#/components/schemas/ProvisioningOperation"
    ]


def compatible(old, new):
    for path, item in old["paths"].items():
        if path == "/api/servers":
            continue
        if path not in new["paths"]:
            raise AssertionError(f"{path} removed")
        updated = new["paths"][path]
        unchanged(item, updated, path)
        for method, operation in item.items():
            if method == "parameters":
                continue
            name = operation["operationId"]
            if updated[method].get("x-astro-grant") != GRANTS[name]:
                raise AssertionError(f"{name} grant changed")
            for code, definition in updated[method]["responses"].items():
                contract = response(new, definition)
                required = required_headers(name, code)
                for key in required:
                    header = contract["headers"][key]
                    if not header.get("required"):
                        raise AssertionError(f"{name} {code} {key} must be required")
                schema = contract["content"]["application/json"]["schema"]
                if int(code) >= 400 and name != "getCaller":
                    ref = "IpAclError" if "IpAcl" in name else "StatusError"
                    if schema.get("$ref") != f"#/components/schemas/{ref}":
                        raise AssertionError(f"{name} {code} error schema changed")
    for section, entries in old["components"].items():
        if section in {"examples", "headers"}:
            continue
        for name, value in entries.items():
            if name in {"CreateServerRequest", "ProvisioningOperation"}:
                continue
            current = new["components"][section].get(name)
            unchanged(value, current, f"{section}/{name}")


def check_schema(document, schema, value):
    validator = Draft202012Validator(
        {"components": document["components"], **schema}, format_checker=FormatChecker()
    )
    validator.validate(value)


def response(document, spec):
    if "$ref" in spec:
        return document["components"]["responses"][spec["$ref"].split("/")[-1]]
    return spec


def required_headers(name, code):
    required = ["Cache-Control"]
    if code == "401":
        required.append("WWW-Authenticate")
    if name in SUBMISSIONS and code in {"200", "202"}:
        required.append("Location")
    if code == "405":
        required.append("Allow")
    return required


def validate_response(document, record):
    for path, item in document["paths"].items():
        if re.fullmatch(re.sub(r"\{[^}]+\}", "[^/]+", path), record["path"]):
            break
    else:
        raise AssertionError(f"Unknown path {record['path']}")
    operation, = (v for k, v in item.items() if k != "parameters")
    name = operation["operationId"]
    code = str(record["status"])
    spec = response(document, operation["responses"][code])
    headers = record["headers"]
    expected = {"Cache-Control": "no-store"}
    if code == "401":
        expected["WWW-Authenticate"] = "Bearer"
    if name in SUBMISSIONS and code in {"200", "202"}:
        body = record["body"]
        if body["server_id"] != record["path"].split("/")[2]:
            raise AssertionError(f"{name} accepted the wrong server")
        expected["Location"] = f"/api/{body['server_id']}/operations/{body['operation_id']}"
    if code == "405":
        expected["Allow"] = next(k.upper() for k in item if k != "parameters")
    for header, value in expected.items():
        definition = spec["headers"][header]
        if headers.get(header.lower()) != value:
            raise AssertionError(f"{name} {code} missing or incorrect {header}")
        check_schema(document, definition["schema"], value)
    if headers.get("content-type") != "application/json":
        raise AssertionError(f"{name} {code} is not JSON")
    check_schema(document, spec["content"]["application/json"]["schema"], record["body"])
    if record["status"] >= 400 and record["body"].keys() != {"code"}:
        raise AssertionError(f"{name} {code} unexpected error fields")
    return name, record["status"]


class Contract(unittest.TestCase):
    def test_compatible(self):
        compatible(BASELINE, DOCUMENT)

    def test_breaking_changes(self):
        for change in ("route", "grant", "field", "required", "header", "request"):
            with self.subTest(change=change):
                candidate = copy.deepcopy(DOCUMENT)
                status = candidate["components"]["schemas"]["Status"]
                if change == "route":
                    del candidate["paths"]["/api/{server}/players"]
                elif change == "grant":
                    candidate["paths"]["/api/{server}/start"]["post"]["x-astro-grant"] = "view"
                elif change == "field":
                    del status["properties"]["local"]
                elif change == "header":
                    del candidate["components"]["responses"]["LifecycleReplay"]["headers"]["Location"]
                elif change == "request":
                    candidate["components"]["parameters"]["IdempotencyKey"]["schema"]["maxLength"] = 64
                else:
                    status["required"].append("last_saved_at")
                with self.assertRaises((AssertionError, KeyError)):
                    compatible(BASELINE, candidate)

    def test_optional_response_field(self):
        candidate = copy.deepcopy(DOCUMENT)
        candidate["components"]["schemas"]["Status"]["properties"]["extra"] = {"type": "string"}
        compatible(BASELINE, candidate)

    def test_live_fixtures(self):
        with tempfile.TemporaryDirectory() as directory:
            report = Path(directory) / "responses.jsonl"
            report.touch()
            subprocess.run(
                ["cargo", "test", "--locked", "--test", "status"],
                cwd=ROOT, check=True, env={**os.environ, "ASTRO_API_CONTRACT_REPORT": str(report)},
            )
            records = [json.loads(line) for line in report.read_text().splitlines()]
        seen = set()
        for record in records:
            with self.subTest(path=record["path"], status=record["status"]):
                seen.add(validate_response(DOCUMENT, record))
        self.assertLessEqual(GRANTS.keys(), {name for name, code in seen if code in {200, 202}})
        self.assertLessEqual({401, 403, 404, 409, 503}, {code for _, code in seen})


if __name__ == "__main__":
    BASELINE = released()
    DOCUMENT = yaml.safe_load((ROOT / SCHEMA).read_text(encoding="utf-8"))
    unittest.main(argv=sys.argv[:1])
