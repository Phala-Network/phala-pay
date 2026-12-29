"""Explorer URLs, kept in parity with the JS SDK's viem chain registry by shared fixtures."""

import re

# Wallet metadata from viem/chains, checked against the shared explorer fixture.
_NETWORKS = {
    1: ("Ethereum", "https://etherscan.io", False),
    11155111: ("Sepolia", "https://sepolia.etherscan.io", True),
    8453: ("Base", "https://basescan.org", False),
    84532: ("Base Sepolia", "https://sepolia.basescan.org", True),
    42161: ("Arbitrum One", "https://arbiscan.io", False),
    10: ("OP Mainnet", "https://optimistic.etherscan.io", False),
    137: ("Polygon", "https://polygonscan.com", False),
    80002: ("Polygon Amoy", "https://amoy.polygonscan.com", True),
    56: ("BNB Smart Chain", "https://bscscan.com", False),
    97: ("BNB Smart Chain Testnet", "https://testnet.bscscan.com", True),
    43114: ("Avalanche", "https://snowtrace.io", False),
    43113: ("Avalanche Fuji", "https://testnet.snowtrace.io", True),
    130: ("Unichain", "https://uniscan.xyz", False),
    1301: ("Unichain Sepolia", "https://sepolia.uniscan.xyz", True),
    480: ("World Chain", "https://worldscan.org", False),
    4801: ("World Chain Sepolia", "https://sepolia.worldscan.org", True),
    42220: ("Celo", "https://celoscan.io", False),
    11142220: ("Celo Sepolia Testnet", "https://celo-sepolia.blockscout.com", True),
    146: ("Sonic", "https://sonicscan.org", False),
    143: ("Monad", "https://monadscan.com", False),
    10143: ("Monad Testnet", "https://testnet.monadexplorer.com", True),
    57073: ("Ink", "https://explorer.inkonchain.com", False),
    763373: ("Ink Sepolia", "https://explorer-sepolia.inkonchain.com", True),
}


def is_testnet(chain_id: int) -> bool:
    """Whether the chain is a known public test network."""
    network = _NETWORKS.get(chain_id)
    return network[2] if network else False


def network_name(chain_id: int) -> str:
    """Human network name, or ``Chain <id>`` for an unknown network."""
    network = _NETWORKS.get(chain_id)
    return network[0] if network else f"Chain {chain_id}"


def transaction_url(chain_id: int, tx_hash: str) -> str | None:
    """Explorer URL, or None for an unknown network or malformed transaction hash."""
    if re.fullmatch(r"0x[0-9a-fA-F]{64}", tx_hash) is None:
        return None
    network = _NETWORKS.get(chain_id)
    return f"{network[1]}/tx/{tx_hash}" if network else None


def address_url(chain_id: int, address: str) -> str | None:
    """Explorer URL, or None for an unknown network or malformed address."""
    if re.fullmatch(r"0x[0-9a-fA-F]{40}", address) is None:
        return None
    network = _NETWORKS.get(chain_id)
    return f"{network[1]}/address/{address}" if network else None
