import type { Chain } from "viem";
import { base, baseSepolia, mainnet, sepolia } from "viem/chains";

// Snapshot the wallet fields from viem/chains. Consumers on the viem 2.21 peer
// floor lack some newer exports. No chain-specific formatters are needed for ERC-20 sends.
function walletChain(
  id: number, name: string, currency: string, symbol: string, rpc: string, explorer: string, testnet = false,
): Chain {
  return {
    id, name, testnet,
    nativeCurrency: { name: currency, symbol, decimals: 18 },
    rpcUrls: { default: { http: [rpc] } },
    blockExplorers: { default: { name, url: explorer } },
  };
}

/** Chains a wallet can be asked to add; any other chain must already be in the wallet. */
const CHAINS: readonly { chain: Chain; icon?: "ethereum" | "base" }[] = [
  { chain: mainnet, icon: "ethereum" },
  { chain: sepolia, icon: "ethereum" },
  { chain: base, icon: "base" },
  { chain: baseSepolia, icon: "base" },
  { chain: walletChain(42161, "Arbitrum One", "Ether", "ETH", "https://arb1.arbitrum.io/rpc", "https://arbiscan.io") },
  { chain: walletChain(10, "OP Mainnet", "Ether", "ETH", "https://mainnet.optimism.io", "https://optimistic.etherscan.io") },
  { chain: walletChain(137, "Polygon", "POL", "POL", "https://polygon.drpc.org", "https://polygonscan.com") },
  { chain: walletChain(80002, "Polygon Amoy", "POL", "POL", "https://polygon-amoy.drpc.org", "https://amoy.polygonscan.com", true) },
  { chain: walletChain(56, "BNB Smart Chain", "BNB", "BNB", "https://56.rpc.thirdweb.com", "https://bscscan.com") },
  { chain: walletChain(97, "BNB Smart Chain Testnet", "BNB", "tBNB", "https://data-seed-prebsc-1-s1.bnbchain.org:8545", "https://testnet.bscscan.com", true) },
  { chain: walletChain(43114, "Avalanche", "Avalanche", "AVAX", "https://api.avax.network/ext/bc/C/rpc", "https://snowtrace.io") },
  { chain: walletChain(43113, "Avalanche Fuji", "Avalanche Fuji", "AVAX", "https://api.avax-test.network/ext/bc/C/rpc", "https://testnet.snowtrace.io", true) },
  { chain: walletChain(130, "Unichain", "Ether", "ETH", "https://mainnet.unichain.org/", "https://uniscan.xyz") },
  { chain: walletChain(1301, "Unichain Sepolia", "Ether", "ETH", "https://sepolia.unichain.org", "https://sepolia.uniscan.xyz", true) },
  { chain: walletChain(480, "World Chain", "Ether", "ETH", "https://worldchain-mainnet.g.alchemy.com/public", "https://worldscan.org") },
  { chain: walletChain(4801, "World Chain Sepolia", "Ether", "ETH", "https://worldchain-sepolia.g.alchemy.com/public", "https://sepolia.worldscan.org", true) },
  { chain: walletChain(42220, "Celo", "CELO", "CELO", "https://forno.celo.org", "https://celoscan.io") },
  { chain: walletChain(11142220, "Celo Sepolia Testnet", "CELO", "S-CELO", "https://forno.celo-sepolia.celo-testnet.org", "https://celo-sepolia.blockscout.com", true) },
  { chain: walletChain(146, "Sonic", "Sonic", "S", "https://rpc.soniclabs.com", "https://sonicscan.org") },
  { chain: walletChain(143, "Monad", "Monad", "MON", "https://rpc.monad.xyz", "https://monadscan.com") },
  { chain: walletChain(10143, "Monad Testnet", "Testnet MON Token", "MON", "https://testnet-rpc.monad.xyz", "https://testnet.monadexplorer.com", true) },
  { chain: walletChain(57073, "Ink", "Ether", "ETH", "https://rpc-gel.inkonchain.com", "https://explorer.inkonchain.com") },
  { chain: walletChain(763373, "Ink Sepolia", "Sepolia Ether", "ETH", "https://rpc-gel-sepolia.inkonchain.com", "https://explorer-sepolia.inkonchain.com", true) },
];

/** Icon family stored with the chain registry, including testnets. */
export function networkIconName(chainId: number): "ethereum" | "base" | undefined {
  return CHAINS.find(({ chain }) => chain.id === chainId)?.icon;
}

export function knownChain(chainId: number): Chain | undefined {
  return CHAINS.find(({ chain }) => chain.id === chainId)?.chain;
}

/** A human name for the network, for example `Sepolia`. */
export function networkName(chainId: number): string {
  return knownChain(chainId)?.name ?? `Chain ${chainId}`;
}

/** Whether the chain is a known test network, such as Sepolia; false for an unknown chain. */
export function isTestnet(chainId: number): boolean {
  return knownChain(chainId)?.testnet === true;
}

/** The block explorer link for a transaction, when the chain is known. */
export function transactionUrl(chainId: number, hash: string): string | undefined {
  return explorerUrl(chainId, "tx", hash);
}

/** The block explorer link for an address or token contract, when the chain is known. */
export function addressUrl(chainId: number, address: string): string | undefined {
  return explorerUrl(chainId, "address", address);
}

function explorerUrl(chainId: number, kind: "tx" | "address", value: string): string | undefined {
  const explorer = knownChain(chainId)?.blockExplorers?.default.url;
  return explorer === undefined ? undefined : `${explorer}/${kind}/${value}`;
}
