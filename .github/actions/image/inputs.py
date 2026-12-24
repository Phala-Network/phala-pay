#!/usr/bin/env python3
"""List every tracked file an image build reads: the mode, content hash, and path of each.

The build's context is the whole repository, as in deploy/verify-image.sh; this list is the image's
cache key. The files are the Dockerfile, the ignore files Docker applies to it, what it copies from
the context, and this action, which sets the builder and the build arguments. An instruction this
cannot read is an error, so that no input is missing from the key.

Usage: inputs.py DOCKERFILE
"""
import re
import subprocess
import sys
from pathlib import Path


def sources(text: str) -> list[str]:
    """The context paths a Dockerfile's text copies."""
    lines = [line for line in text.splitlines() if not re.match(r"\s*#", line)]
    paths = []
    for line in re.sub(r"\\[ \t]*\n", " ", "\n".join(lines)).splitlines():
        instruction, *words = line.split() or [""]
        instruction = instruction.upper()
        flags = [word for word in words if word.startswith("--")]
        arguments = [word for word in words if not word.startswith("--")]
        unreadable = SystemExit(f"cannot tell what this reads from the context: {line}")
        if instruction == "ONBUILD":
            raise unreadable
        if instruction == "RUN":
            # Without a type a mount is a bind mount, and without `from` it is of the context.
            if any(
                flag.startswith("--mount")
                and "from=" not in flag
                and not re.search(r"type=(cache|tmpfs|secret|ssh)\b", flag)
                for flag in flags
            ):
                raise unreadable
        elif instruction in ("COPY", "ADD") and not any(f.startswith("--from=") for f in flags):
            if len(arguments) < 2:
                raise unreadable
            for source in arguments[:-1]:
                if instruction == "ADD" and source.startswith("https://"):
                    continue
                # Patterns, variables, heredocs, and the JSON form.
                if not re.fullmatch(r"[\w./-]+", source):
                    raise unreadable
                paths.append(source)
    return paths


def main() -> None:
    dockerfile = sys.argv[1]
    list_files = ["git", "ls-files", "--stage"]
    required = [dockerfile, ".github/actions/image", *sources(Path(dockerfile).read_text())]
    # Docker uses the Dockerfile's own ignore file, if any, instead of the root's.
    ignores = [".dockerignore", f"{dockerfile}.dockerignore"]
    for command in (
        [*list_files, "--error-unmatch", "--", *required],
        [*list_files, "--", *ignores],
    ):
        print(subprocess.run(command, check=True, capture_output=True, text=True).stdout, end="")


if __name__ == "__main__":
    main()
