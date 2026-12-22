"""Reports how Discord's newest OpenAPI schema differs from the vendored one.

Usage: python codegen/compare_schema.py [NEWEST]

Downloads the newest schema unless NEWEST names a local file. Exits with 1
when the two differ. In GitHub Actions the report also goes to the run's
summary.
"""

import json
import os
import sys
import urllib.request
from pathlib import Path

VENDORED = Path(__file__).parent / "spec" / "v10" / "openapi.json"
NEWEST = "https://raw.githubusercontent.com/discord/discord-api-spec/main/specs/openapi.json"
METHODS = {"get", "put", "post", "patch", "delete"}


def entries(schema: dict) -> dict:
    """The operations and component schemas by name."""
    found = {}
    for path, item in schema["paths"].items():
        for method, operation in item.items():
            if method in METHODS:
                found[f"{method.upper()} {path}"] = operation
    for name, definition in schema["components"]["schemas"].items():
        found[f"schema {name}"] = definition
    return found


def main() -> int:
    if len(sys.argv) > 1:
        newest = json.loads(Path(sys.argv[1]).read_bytes())
    else:
        with urllib.request.urlopen(NEWEST, timeout=60) as response:
            newest = json.load(response)
    vendored = json.loads(VENDORED.read_bytes())
    if newest == vendored:
        print("The vendored schema is up to date.")
        return 0

    old, new = entries(vendored), entries(newest)
    lines = ["## Discord changed its API schema", ""]
    lines += [f"- added: `{name}`" for name in sorted(new.keys() - old.keys())]
    lines += [f"- removed: `{name}`" for name in sorted(old.keys() - new.keys())]
    lines += [
        f"- changed: `{name}`"
        for name in sorted(new.keys() & old.keys())
        if new[name] != old[name]
    ]
    if len(lines) == 2:
        lines.append("Only parts outside the operations and schemas changed.")
    lines += [
        "",
        "Update `codegen/spec.lock` and the vendored file, then run "
        "`cargo run -p rda-codegen -- generate`.",
    ]
    report = "\n".join(lines) + "\n"
    print(report)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as file:
            file.write(report)
    return 1


if __name__ == "__main__":
    sys.exit(main())
