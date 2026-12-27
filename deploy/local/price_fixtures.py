"""Hermetic price sources on the local production-chain-id Anvils (chains.compose.yml).

The CVM rehearsal and the restore drill keep the committed routes on their on-chain pricing path:
`install` puts Chainlink-compatible feeds and a Uniswap V2-compatible pair at the reviewed mainnet
addresses, and `twap-history` mines the price window topup needs before it prices PHA.

    price_fixtures.py install MAINNET_RPC BASE_RPC             prints the pair's timestamp
    price_fixtures.py twap-history MAINNET_RPC BASE_RPC PAIR_TIMESTAMP POLICY
                                                               prints the samples' SQL
"""

from __future__ import annotations

import json
import subprocess
import sys
import time
import urllib.request
from pathlib import Path
from typing import Any

CONTRACTS = Path(__file__).resolve().parents[2] / "contracts"

ETH_FEED = "0x5f4eC3Df9cbd43714FE2740f5E3616155c5b8419"
USDC_FEED = "0x8fFfFfd4AfB6115b954Bd326cbe7B4BA576818f6"
USDT_FEED = "0x3E7d1eAB13ad0104d2750B8863b489D65364e32D"
SEQUENCER_FEED = "0xBCF85224fc0756B9Fa45aA7892530B47e10b6433"  # Base
PAIR = "0x8867f20c1c63baccec7617626254a060eeb0e61e"
PHA = 0x6C5BA91642F10282B576D91922AE6448C9D52F4E
WETH = 0xC02AAA39B223FE8D0A0E5C4F27EAD9083C756CC2

PHA_RESERVE = 100_000 * 10**18
WETH_RESERVE = 100 * 10**18
WINDOW_S = 1800  # the pair's last trade, and the seeded history, are this far back
SAMPLES = 7
SAMPLE_INTERVAL_S = 300
MAINNET_BLOCK_S = 12
BLOCKHASH_REACH = 256  # blocks


def rpc(url: str, method: str, *params: object) -> Any:
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    request = urllib.request.Request(url, body, {"content-type": "application/json"})
    with urllib.request.urlopen(request, timeout=30) as response:
        answer = json.load(response)
    if "error" in answer:
        raise RuntimeError(f"{method}: {answer['error']}")
    return answer["result"]


def block_timestamp(url: str) -> int:
    return int(rpc(url, "eth_getBlockByNumber", "latest", False)["timestamp"], 16)


def runtime_code(contract: str) -> str:
    return subprocess.run(
        ["forge", "inspect", f"test/mocks/PriceFixtures.sol:{contract}", "deployedBytecode"],
        cwd=CONTRACTS,
        check=True,
        stdout=subprocess.PIPE,
        text=True,
    ).stdout.strip()


def install_contract(url: str, address: str, code: str, slots: list[int]) -> None:
    """Puts `code` at `address`, with `slots` as its storage from slot 0."""
    rpc(url, "anvil_setCode", address, code)
    for slot, value in enumerate(slots):
        rpc(url, "anvil_setStorageAt", address, f"0x{slot:064x}", f"0x{value:064x}")


def install(mainnet: str, base: str) -> int:
    """Installs the feeds and the pair, and returns the timestamp the pair was built for."""
    aggregator, pair = runtime_code("MockPriceAggregator"), runtime_code("MockUniswapV2Pair")
    # MockPriceAggregator's slots: decimals, answer, roundId, startedAt, updatedAt, answeredInRound.
    now = block_timestamp(mainnet)
    for feed, answer in ((ETH_FEED, 2000 * 10**8), (USDC_FEED, 10**8), (USDT_FEED, 10**8)):
        install_contract(mainnet, feed, aggregator, [8, answer, 1, now, now, 1])
    # The sequencer has been up (answer 0) for two hours.
    now = block_timestamp(base)
    install_contract(base, SEQUENCER_FEED, aggregator, [0, 0, 1, now - 7200, now, 1])
    # MockUniswapV2Pair's slots: token0, token1, packed reserves and timestamp, both cumulatives.
    now = block_timestamp(mainnet)
    traded_at = (now - WINDOW_S) & 0xFFFFFFFF
    reserves = PHA_RESERVE | WETH_RESERVE << 112 | traded_at << 224
    install_contract(mainnet, PAIR, pair, [PHA, WETH, reserves, 0, 0])
    return now


def mine_at(url: str, timestamp: int) -> None:
    rpc(url, "anvil_setNextBlockTimestamp", timestamp)
    rpc(url, "evm_mine")


def twap_history(mainnet: str, base: str, pair_timestamp: int, policy: str) -> str:
    """Mines the samples of one price window ending about now, and returns the SQL that records them
    as topup's sampler does, one per five minutes, under the TWAP `policy` (the route's, verbatim).

    Time is compressed, but every row carries a real local block hash, so the reader's restart and
    reorganization checks still run. EVM BLOCKHASH reaches 256 blocks back, so the window and its
    sampling margin must fit in that at mainnet's block interval.
    """
    if (json.loads(policy)["window_s"] + SAMPLE_INTERVAL_S) / MAINNET_BLOCK_S >= BLOCKHASH_REACH:
        raise ValueError("the TWAP window plus its sampling margin exceeds BLOCKHASH's reach")
    # The first sample must follow Anvil's real head, even when the setup was fast.
    now = int(time.time())
    timestamp = start = max(block_timestamp(mainnet) + 1, now - WINDOW_S - SAMPLE_INTERVAL_S)
    if start + WINDOW_S > now:
        raise ValueError("the price window must begin at least thirty minutes ago")
    spot = (WETH_RESERVE << 112) // PHA_RESERVE
    rows = []
    for index in range(SAMPLES):
        mine_at(mainnet, start + index * SAMPLE_INTERVAL_S)
        # Number, hash, and timestamp together, from the block actually mined.
        block = rpc(mainnet, "eth_getBlockByNumber", "latest", False)
        number, timestamp = int(block["number"], 16), int(block["timestamp"], 16)
        elapsed = (timestamp - (pair_timestamp - WINDOW_S)) & 0xFFFFFFFF
        sample = {
            "block": number,
            "hash": block["hash"],
            "timestamp": timestamp,
            "cumulative": f"0x{spot * elapsed % 2**256:064x}",
            "spot": f"0x{spot:064x}",
        }
        rows.append(f"('{policy}', {number}, {timestamp}, '{json.dumps(sample)}')")
    # Price readers pin two blocks below the head: make the last sample available there.
    for index in (1, 2):
        mine_at(mainnet, timestamp + MAINNET_BLOCK_S * index)
        rpc(base, "evm_mine")
    rpc(mainnet, "anvil_setIntervalMining", MAINNET_BLOCK_S)
    rpc(base, "anvil_setIntervalMining", 1)
    return (
        "INSERT INTO price_twap_observations (policy, block_number, block_timestamp, sample)\n"
        "VALUES\n" + ",\n".join(rows) + ";"
    )


def main() -> None:
    match sys.argv[1:]:
        case ["install", mainnet, base]:
            print(install(mainnet, base))
        case ["twap-history", mainnet, base, pair_timestamp, policy]:
            print(twap_history(mainnet, base, int(pair_timestamp), policy))
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main()
