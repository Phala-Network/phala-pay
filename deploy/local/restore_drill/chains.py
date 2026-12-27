"""The drill's chains: the committed routes' contracts and prices on local Anvils.

They outlive the source's loss and the replacement's boot, as public chains do.
"""

from __future__ import annotations

import json
import time
from typing import Any

import price_fixtures

from .stack import CONTRACTS, LOCAL, ROOT, Stack, output, require

FACTORY = "0x45466D37587E6E46DC35eB96b74ba3D3b1E5b747"
PYTHON_IMAGE = (
    "python:3.14-slim-trixie"
    "@sha256:caaf356f40667c496d405780745b9ac25771c189a51dfcc42430d531ea09f8a2"
)
# Each Anvil of deploy/local/chains.compose.yml by the chain id it stands in for.
ANVILS = {
    11155111: "anvil",
    84532: "anvil-base-sepolia",
    1: "anvil-mainnet-price",
    8453: "anvil-base-mainnet-price",
}
# The payment chains, which the committed routes name.
NETWORKS = {11155111: "sepolia", 84532: "base-sepolia"}
DEPLOY_CONTRACTS = ROOT / "deploy/contracts"


def common(stack: Stack, script: str, *arguments: str) -> str:
    """Runs a line of Bash with the helpers of deploy/contracts/common.sh."""
    source = f'source "{DEPLOY_CONTRACTS}/common.sh"; {script}'
    return stack.run(["bash", "-c", source, "restore-drill", *arguments]).strip()


def start_chains(stack: Stack, *, derived: tuple[str, str, str]) -> None:
    """Starts the chains with the canonical contracts, and configures topup to read them through
    certificate-verified relays. `derived` is a treasury and salt whose forwarder address the
    merchant's signed records name, and that address.
    """
    # Set after the image builds, which must not age the price fixtures.
    stack.env["LOCAL_PRICE_CHAIN_TIMESTAMP"] = str(int(time.time()) - 1950)
    stack.compose("up", "-d", "--wait", *ANVILS.values(), "price-stub")
    urls = {
        chain: f"http://{stack.compose('port', service, '8545').strip()}"
        for chain, service in ANVILS.items()
    }
    for url in urls.values():
        common(stack, 'install_anvil_multicall3 "$1"', url)
    price_fixtures.install(urls[1], urls[8453])
    for chain in (1, 8453):
        price_fixtures.rpc(urls[chain], "anvil_setIntervalMining", 1)

    config = json.loads(topup_config(stack, "show", (stack.environment / "topup.yaml").read_text()))
    for chain, network in NETWORKS.items():
        deploy_contracts(stack, config, chain, network, urls[chain])
    treasury, salt, address = derived
    answer = output(
        [
            "cast",
            "call",
            FACTORY,
            "addressOf(address,bytes32)(address)",
            treasury,
            salt,
            "--rpc-url",
            urls[11155111],
        ]
    )
    require(answer.strip().lower() == address, "factory fixture address changed")
    serve_over_tls(stack, config)


def topup_config(stack: Stack, command: str, config: str) -> str:
    """`topup config COMMAND` on a configuration, in the service image without a network."""
    run = ["docker", "run", "--rm", "-i", "--network", "none", stack.service_image]
    return stack.run([*run, "topup", "config", command, "/dev/stdin"], stdin=config)


def deploy_contracts(
    stack: Stack, config: dict[str, Any], chain: int, network: str, url: str
) -> None:
    """Deploys the canonical factory, then puts local token and oracle code at the addresses the
    configuration names, so the merchant's signed records stay valid."""
    proxy, factory = DEPLOY_CONTRACTS / "deploy-proxy.sh", DEPLOY_CONTRACTS / "deploy-factory.sh"
    stack.run([proxy, "--rpc-url", url, "--local-fund", "--broadcast"])
    private_key = common(stack, 'echo "$ANVIL_PRIVATE_KEY"')
    target = f"{network}/a={url}"
    output([factory, "--rpc", target, "--broadcast"], env={**stack.env, "PRIVATE_KEY": private_key})

    owner = output(["cast", "wallet", "address", "--private-key", private_key]).strip()
    sandbox = ROOT / "deploy/sandbox/deploy-test-contracts.sh"
    deployed = json.loads(stack.run([sandbox, "--rpc-url", url, "--anvil-unlocked", owner]))

    def code(address: str) -> str:
        return str(price_fixtures.rpc(url, "eth_getCode", address, "latest"))

    def token(contract: str) -> str:
        created = output(
            [
                "forge",
                "create",
                f"test/mocks/MockTokens.sol:{contract}",
                "--rpc-url",
                url,
                "--unlocked",
                "--from",
                owner,
                "--broadcast",
                "--json",
            ],
            env=stack.env,
            cwd=CONTRACTS,
        )
        return code(json.loads(created)["deployedTo"])

    tokens = {
        "pha": code(deployed["test_token"]),
        "usdc": token("UsdcLikeToken"),
        "usdt": token("UsdtLikeToken"),
    }
    oracle = code(deployed["sanctions_oracle"])
    for route in config["routes"]:
        if route["chain"]["chain_id"] == chain:
            asset = route["asset"]
            price_fixtures.rpc(url, "anvil_setCode", asset["contract"], tokens[asset["symbol"]])
            price_fixtures.rpc(url, "anvil_setCode", route["chain"]["sanctions_oracle"], oracle)


def serve_over_tls(stack: Stack, config: object) -> None:
    """Independent HTTPS names, with verified certificates, for both sources of every chain."""
    key, certificate = stack.work / "rpc-key.pem", stack.work / "rpc-cert.pem"
    stack.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-subj",
            "/CN=rpc.test",
            "-addext",
            "subjectAltName=DNS:*.rpc.test",
            "-keyout",
            key,
            "-out",
            certificate,
        ]
    )
    topup = stack.work / "topup.json"
    topup.write_text(json.dumps(config))
    chains = [f"--chain={chain}=http://{service}:8545" for chain, service in ANVILS.items()]
    stack.run(
        [
            "python3",
            LOCAL / "rpc-tls.py",
            topup,
            stack.work / "rpc-tls.json",
            "--restore-check-overlay",
            stack.work / "restore-rpc-tls.json",
            "--certificate",
            certificate,
            "--key",
            key,
            "--image",
            PYTHON_IMAGE,
            *chains,
        ]
    )
    topup_config(stack, "check", topup.read_text())
    topup.replace(stack.environment / "topup.yaml")
