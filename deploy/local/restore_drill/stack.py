"""The drill's disposable Compose stack: its commands, its database, and what it leaves behind."""

from __future__ import annotations

import base64
import contextlib
import json
import os
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[3]
LOCAL = ROOT / "deploy/local"
CONTRACTS = ROOT / "contracts"
ADMIN_KEY_ID = "local-admin/v1"
# The keys of the local object store (deploy/local/s3.compose.yml).
SOURCE_STORAGE = ("topup-s3", "topup-s3-secret-key")
RESTORE_STORAGE = ("topup-restore-read", "topup-restore-read-secret")

IN_STACK = Path(__file__).with_name("in_stack.py").read_text()


class DrillError(Exception):
    """A drill check that did not hold."""


def require(condition: object, message: str) -> None:
    if not condition:
        raise DrillError(message)


def output(
    command: Sequence[str | Path],
    *,
    stdin: str = "",
    env: Mapping[str, str] | None = None,
    cwd: Path | None = None,
    quiet: bool = False,
    timeout: float | None = None,
) -> str:
    """Runs a command that must succeed, within `timeout` seconds if given, and returns its stdout.
    Its stderr goes to the log, or with `quiet` only into the error it raises."""
    return subprocess.run(
        command,
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE if quiet else None,
        text=True,
        input=stdin,
        env=env,
        cwd=cwd,
        timeout=timeout,
    ).stdout


def wait_for[T](what: str, ready: Callable[[], T], *, every: float = 1, limit: float = 150) -> T:
    """Polls `ready` until it holds, and returns its value. An error of a stack still starting
    counts as not ready."""
    deadline = time.monotonic() + limit
    last: Exception | None = None
    while True:
        try:
            if value := ready():
                return value
        except (subprocess.CalledProcessError, DrillError, ValueError) as error:
            last = error
        if time.monotonic() >= deadline:
            raise DrillError(f"timed out waiting for {what}") from last
        time.sleep(every)


class Ed25519Key:
    """An ed25519 key that OpenSSL signs with, from its 32-byte seed."""

    def __init__(self, directory: Path, name: str, seed: bytes | None = None) -> None:
        self.seed = seed or secrets.token_bytes(32)
        self.pem = directory / f"{name}.pem"
        der = bytes.fromhex("302e020100300506032b657004220420") + self.seed
        encoded = base64.b64encode(der).decode()
        self.pem.write_text(f"-----BEGIN PRIVATE KEY-----\n{encoded}\n-----END PRIVATE KEY-----\n")

    def _openssl(self, *arguments: str | Path) -> bytes:
        return subprocess.run(["openssl", *arguments], check=True, stdout=subprocess.PIPE).stdout

    def public(self) -> str:
        der = self._openssl("pkey", "-in", self.pem, "-pubout", "-outform", "DER")
        return base64.b64encode(der[-32:]).decode()

    def sign(self, content: bytes) -> str:
        with tempfile.NamedTemporaryFile(dir=self.pem.parent) as file:
            file.write(content)
            file.flush()
            signature = self._openssl(
                "pkeyutl", "-sign", "-rawin", "-inkey", self.pem, "-in", file.name
            )
        return base64.b64encode(signature).decode()


@dataclass(frozen=True)
class Answer:
    """An HTTP answer, as in_stack.py reports it."""

    status: int
    headers: dict[str, str]
    body: str

    def json(self) -> Any:
        return json.loads(self.body)

    def expect(self, status: int) -> Any:
        """The body of an answer that must have `status`."""
        require(self.status == status, f"expected {status}, got {self.status}: {self.body}")
        return self.json() if self.body else None


class Stack:
    """The rendered compose with the local and drill overlays, as project `name`.

    It starts as the service variant, the source; `replace` makes it the restore-check variant.
    Nothing is bind-mounted, since CI's Docker daemon cannot see the checkout
    (restore-drill.compose.yml).
    """

    def __init__(self, name: str, *, merchant: bool) -> None:
        self.name = name
        self.profiles = ["--profile", "merchant"] if merchant else []
        self.restore_check = False
        self.started = False
        self.work = Path(tempfile.mkdtemp(prefix="restore-drill."))
        self.environment = self.work / "environment"
        self.admin = Ed25519Key(self.work, "admin")
        self.keep_contracts_out = (CONTRACTS / "out").exists()
        # Per-run image tags keep concurrent checkouts from replacing this drill's images.
        self.images = {
            "TOPUP_LOCAL_SERVICE_IMAGE": f"phala-pay:{name}",
            "TOPUP_LOCAL_POSTGRES_IMAGE": f"phala-pay-postgres-walg:{name}",
            "TOPUP_LOCAL_DSTACK_IMAGE": f"phala-pay-dstack-simulator:{name}",
            "TOPUP_LOCAL_PRODUCT_IMAGE": f"phala-pay-reference-product:{name}",
        }
        self.service_image = self.images["TOPUP_LOCAL_SERVICE_IMAGE"]
        self.env = {
            **os.environ,
            **self.images,
            "SOURCE_DATE_EPOCH": os.environ.get("SOURCE_DATE_EPOCH")
            or output(["git", "-C", ROOT, "log", "-1", "--pretty=%ct"]).strip(),
            "TOPUP_PRICE_STUB_SERVER": (LOCAL / "price_stub.py").read_text(),
            # Contract deployments write here, and their artifacts where the scripts read them.
            "FOUNDRY_CACHE_PATH": str(self.work / "cache"),
            "FOUNDRY_BROADCAST": str(self.work / "broadcast"),
            "FOUNDRY_OUT": str(CONTRACTS / "out"),
        }
        self.use_storage(SOURCE_STORAGE)
        self.run(
            [
                LOCAL / "environment.sh",
                "--admin-key-id",
                ADMIN_KEY_ID,
                "--admin-public-key",
                self.admin.public(),
                self.environment,
            ]
        )

    def run(self, command: Sequence[str | Path], *, stdin: str = "") -> str:
        """Runs a host command with the stack's environment."""
        return output(command, stdin=stdin, env=self.env)

    def use_storage(self, credentials: tuple[str, str]) -> None:
        """Which object-store key the drill's own storage tool (service `restore`) uses."""
        self.env["TOPUP_DRILL_S3_ACCESS_KEY_ID"] = credentials[0]
        self.env["TOPUP_DRILL_S3_SECRET_ACCESS_KEY"] = credentials[1]

    # Compose

    def compose(self, *arguments: str) -> str:
        """A Compose command on the current variant, rendered as for a CVM (local/compose.sh)."""
        files = ["chains.compose.yml", "restore-drill.compose.yml"]
        if not self.restore_check:
            files.append("restore-drill.service.yml")
        overlays = [LOCAL / file for file in files]
        relays = self.work / "rpc-tls.json"  # written once the chains run (chains.py)
        if relays.exists():
            overlays.append(relays)
            if self.restore_check:
                overlays.append(self.work / "restore-rpc-tls.json")
        command: list[str | Path] = [LOCAL / "compose.sh"]
        if self.restore_check:
            command.append("--restore-check")
        command += ["--environment-dir", self.environment, "-p", self.name]
        for overlay in overlays:
            command += ["-f", overlay]
        return self.run([*command, *self.profiles, *arguments])

    def exec(
        self, service: str, *command: str, stdin: str = "", timeout: float | None = None
    ) -> str:
        """Runs a command in a running service. The project's labels name it: nothing to render."""
        return output(
            ["docker", "compose", "-p", self.name, "exec", "-T", service, *command],
            stdin=stdin,
            env=self.env,
            quiet=True,
            timeout=timeout,
        )

    def logs(self, service: str) -> list[str]:
        return subprocess.run(
            ["docker", "compose", "-p", self.name, "logs", "--no-log-prefix", service],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        ).stdout.splitlines()

    def storage(self, script: str) -> str:
        """Runs a WAL-G shell script with the drill's storage tool."""
        return self.compose("run", "--rm", "--no-deps", "restore", script)

    def remove_volume(self, volume: str) -> None:
        labels = [f"com.docker.compose.project={self.name}", f"com.docker.compose.volume={volume}"]
        filters = [part for label in labels for part in ("--filter", f"label={label}")]
        found = self.run(["docker", "volume", "ls", "-q", *filters]).strip()
        require(found, f"could not locate drill volume {volume}")
        self.run(["docker", "volume", "rm", found])

    def seed_mock_product(self) -> None:
        """Creates the overlay's project volume and copies the mock product in through the API."""
        volume, seeder = f"{self.name}_drill_mock_product", f"{self.name}-seed"
        project = f"com.docker.compose.project={self.name}"
        labels = ["--label", project, "--label", "com.docker.compose.volume=drill_mock_product"]
        self.run(["docker", "volume", "create", *labels, volume])
        self.run(
            [
                "docker",
                "create",
                "--name",
                seeder,
                "--label",
                project,
                "--volume",
                f"{volume}:/seed",
                "--entrypoint",
                "/bin/true",
                self.images["TOPUP_LOCAL_POSTGRES_IMAGE"],
            ]
        )
        self.run(["docker", "cp", str(LOCAL / "mock-product.py"), f"{seeder}:/seed/"])
        self.run(["docker", "rm", seeder])

    # Database

    def sql(self, statement: str, *, timeout: float | None = None) -> str:
        """Runs a statement as the owner, and returns its unaligned output."""
        return self.exec(
            "postgres",
            *("psql", "-U", "postgres", "-d", "topup", "-Atq", "-v", "ON_ERROR_STOP=1"),
            *("-c", statement),
            timeout=timeout,
        ).strip()

    def sql_file(self, name: str, **variables: str) -> None:
        """Runs one of the package's SQL files with psql variables."""
        settings = [part for item in variables.items() for part in ("-v", "=".join(item))]
        self.exec(
            "postgres",
            *("psql", "-U", "postgres", "-d", "topup", "-v", "ON_ERROR_STOP=1", *settings),
            stdin=Path(__file__).with_name(name).read_text(),
        )

    # The service, on the compose network

    def in_stack(self, request: Mapping[str, object]) -> Any:
        return json.loads(
            self.exec("mock-product", "python3", "-c", IN_STACK, stdin=json.dumps(request))
        )

    def derived_key(self, path: str) -> bytes:
        """The key the service derives at a dstack path."""
        return bytes.fromhex(self.in_stack({"key": path}))

    def http(
        self, method: str, url: str, headers: Mapping[str, str] | None = None, body: str = ""
    ) -> Answer:
        request = {"method": method, "url": url, "headers": dict(headers or {}), "body": body}
        return Answer(**self.in_stack(request))

    def topup(
        self, method: str, path: str, headers: Mapping[str, str] | None = None, body: str = ""
    ) -> Answer:
        return self.http(method, f"http://topup:8080{path}", headers, body)

    def merchant_call(self, method: str, path: str, key: str, body: object = None) -> Answer:
        headers = {"authorization": f"Bearer {key}", "content-type": "application/json"}
        return self.topup(method, path, headers, "" if body is None else json.dumps(body))

    def admin_call(self, method: str, path: str, body: object = None) -> Answer:
        """A request signed with the admin key as an operator signs it, for the variant's own
        origin. A signature is single-use, so each is made in its own second."""
        time.sleep(1)
        file = self.work / "body"
        file.write_text("" if body is None else json.dumps(body))
        signer = ROOT / "deploy/runbooks/sign-admin-request.sh"
        signed = self.run(
            [signer, method, self.public_origin + path, file, self.admin.pem, ADMIN_KEY_ID]
        )
        headers = dict(line.split(": ", 1) for line in signed.splitlines())
        headers["content-type"] = "application/json"
        return self.topup(method, path, headers, file.read_text())

    def read_public_origin(self) -> None:
        """Admin signatures bind to the origin the serving variant was started with."""
        config = json.loads(self.compose("config", "--format", "json"))
        command = config["services"]["topup"]["command"]
        self.public_origin: str = command[command.index("--public-origin") + 1]

    # Lifetime

    def start(self) -> None:
        """Builds the images and starts the chains, after which cleanup removes a stack."""
        version = self.run(["docker", "compose", "version", "--short"]).strip()
        numbers = tuple(int(part) for part in version.lstrip("v").split("-")[0].split("."))
        require(
            numbers >= (2, 24, 4),
            f"Docker Compose {version} is too old; the drill overlay needs 2.24.4+ (!override)",
        )
        config = json.loads(self.compose("--profile", "tools", "config", "--format", "json"))
        volumes = [v for s in config["services"].values() for v in s.get("volumes") or []]
        require(
            all(volume["type"] != "bind" for volume in volumes),
            "the drill stack bind-mounts a host path; CI's Docker daemon cannot see it",
        )
        self.started = True
        jobs = os.environ.get("CARGO_BUILD_JOBS", "4")
        services = ["postgres", "dstack-simulator", "topup"]
        self.compose("build", "--build-arg", f"BUILD_JOBS={jobs}", *services)
        if self.profiles:
            self.compose("build", "product")

    def cleanup(self, *, failed: bool) -> None:
        """Removes everything of this run; each step is tried whatever the others did."""

        def attempt(step: Callable[[], object]) -> None:
            with contextlib.suppress(subprocess.CalledProcessError, OSError):
                step()

        def quietly(*command: str) -> None:
            subprocess.run(command, check=False, capture_output=True)

        if self.started:
            if failed:
                logs = ("logs", "--no-log-prefix", "--tail", "40")
                for service in ("postgres", "topup", "restore-check"):
                    print(f"--- {service} (last 40 lines) ---", file=sys.stderr)
                    subprocess.run(
                        ["docker", "compose", "-p", self.name, *logs, service],
                        check=False,
                        stdout=sys.stderr,
                    )
            self.restore_check = False  # the service variant names every volume of both
            attempt(
                lambda: self.compose(
                    *("--profile", "tools", "down", "--volumes", "--remove-orphans")
                )
            )
        quietly("docker", "rm", "-f", f"{self.name}-seed")
        quietly("docker", "image", "rm", *self.images.values())
        artifacts = CONTRACTS / "out"
        if not self.keep_contracts_out and artifacts.is_dir() and not artifacts.is_symlink():
            attempt(lambda: shutil.rmtree(artifacts))
        attempt(lambda: shutil.rmtree(self.work))
