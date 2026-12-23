import { useEffect, useState } from "react";
import type { WalletClient } from "viem";
import { watchWallets, type EthereumProvider, type Wallet } from "@phala/pay";

export interface WalletChoice {
  id: string;
  name: string;
  /** A data URI, or empty. */
  icon: string;
  wallet: WalletClient | EthereumProvider;
}

/** The wallets to pay with: the page's own `walletClient`, else the browser's as they announce themselves. */
export function useWallets(walletClient: WalletClient | undefined): WalletChoice[] {
  const [discovered, setDiscovered] = useState<Wallet[]>([]);
  useEffect(() => (walletClient === undefined ? watchWallets(setDiscovered) : undefined), [walletClient]);
  return walletClient === undefined
    ? discovered.map(({ info: { uuid, name, icon }, provider }) => ({ id: uuid, name, icon, wallet: provider }))
    : [{ id: "client", name: "your wallet", icon: "", wallet: walletClient }];
}

/**
 * Whether the device is touched, as a phone or tablet is: its own screen cannot be scanned by its
 * own camera. The primary pointer decides, so a laptop with a touch screen is not one.
 */
export function isTouchDevice(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(hover: none) and (pointer: coarse)").matches;
}
