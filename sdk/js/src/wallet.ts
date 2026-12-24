import { submitWalletTransaction } from "./transactions.js";
import { createStore } from "mipd";
import {
  BaseError,
  createClient,
  createWalletClient,
  custom,
  erc20Abi,
  isAddressEqual,
  parseEventLogs,
  SwitchChainError,
  UserRejectedRequestError,
  WaitForTransactionReceiptTimeoutError,
  type Address,
  type Hash,
  type WalletClient,
} from "viem";
import { getChainId, getTransactionReceipt, readContract, waitForTransactionReceipt } from "viem/actions";
import { knownChain, networkName } from "./chains.js";
import { formatUnitsGrouped } from "./format.js";
import {
  quoteTransfer,
  type TokenTransfer,
} from "./payment.js";
import type { ClientQuote } from "./quote.js";
import { followSignal } from "./request.js";

/** EIP-6963 provider info. */
export interface WalletInfo {
  uuid: string;
  name: string;
  /** A data URI. */
  icon: string;
  rdns: string;
}

/** An EIP-1193 provider; viem's `EIP1193Provider` and every injected wallet satisfy it. */
export interface EthereumProvider {
  request(args: { method: string; params?: unknown }): Promise<unknown>;
}

export interface Wallet {
  info: WalletInfo;
  provider: EthereumProvider;
}

/** The legacy `window.ethereum` provider, offered when no wallet announces itself (EIP-6963). */
export const INJECTED_WALLET_UUID = "injected";

/**
 * Discovers browser wallets with EIP-6963 (through mipd's store), falling back to
 * `window.ethereum`, and calls `onChange` with the current list whenever a wallet announces
 * itself. Returns the function that stops listening.
 */
export function watchWallets(onChange: (wallets: Wallet[]) => void): () => void {
  if (typeof window === "undefined") {
    onChange([]);
    return () => undefined;
  }
  const store = createStore();
  const unsubscribe = store.subscribe((details) => onChange(walletsFrom(details)), {
    emitImmediately: true,
  });
  return () => {
    unsubscribe();
    store.destroy();
  };
}

type Announcement = { info?: Partial<WalletInfo>; provider?: unknown };

/** Announcements are untrusted page events: keep well-formed ones, and only data-URI icons. */
function walletsFrom(announcements: readonly Announcement[]): Wallet[] {
  const wallets: Wallet[] = [];
  for (const { info, provider } of announcements) {
    if (!isProvider(provider) || typeof info?.uuid !== "string" || typeof info.name !== "string") {
      continue;
    }
    const icon = typeof info.icon === "string" && info.icon.startsWith("data:image/") ? info.icon : "";
    const rdns = typeof info.rdns === "string" ? info.rdns : "";
    wallets.push({ info: { uuid: info.uuid, name: info.name, icon, rdns }, provider });
  }
  // Wallets that predate EIP-6963, such as some in-app mobile browsers, only set `window.ethereum`.
  const injected = (window as { ethereum?: EthereumProvider }).ethereum;
  if (wallets.length === 0 && injected !== undefined) {
    wallets.push({
      info: { uuid: INJECTED_WALLET_UUID, name: "Browser wallet", icon: "", rdns: "" },
      provider: injected,
    });
  }
  return wallets;
}

function isProvider(value: unknown): value is EthereumProvider {
  return typeof (value as Partial<EthereumProvider> | null | undefined)?.request === "function";
}

export type WalletErrorCode =
  | "rejected"
  | "no_account"
  | "wrong_chain"
  | "insufficient_balance"
  | "failed";

export class WalletError extends Error {
  override readonly name = "WalletError";

  constructor(
    readonly code: WalletErrorCode,
    message: string,
    options?: ErrorOptions,
  ) {
    super(message, options);
  }
}

/**
 * Pays a quote from a wallet: a viem `WalletClient` (for example wagmi's `useWalletClient()`), or an
 * EIP-1193 provider such as a discovered `Wallet`'s. Connects (unless the client already has an
 * account), switches to (or adds) the quote's chain, and sends the ERC-20 `transfer` that the quote's
 * `payment_uri` states. Before sending, it reads the account's token balance and, when it is below
 * the quote's amount, sends nothing and throws `WalletError` `insufficient_balance`: the transfer
 * would revert and still cost gas. When the quote's `expires_at` passed meanwhile, it does not ask the
 * wallet to pay and throws `WalletError` `failed`. Resolves with the transaction hash once the wallet has broadcast
 * it; the checkout's status follows the payment from there.
 */
export async function payWithWallet(
  wallet: WalletClient | EthereumProvider,
  quote: ClientQuote,
): Promise<Hash> {
  const hash = await sendTransfer(wallet, quoteTransfer(quote), quote);
  submitWalletTransaction(quote, hash);
  return hash;
}

/** What became of a sent payment's transaction, as the wallet's node reports it. */
export type PaymentOutcome =
  /** In a block. `hash` differs from the one sent when the payer sped the transaction up. */
  | { status: "confirmed"; hash: Hash }
  /** It paid nothing: it failed on chain, or another transaction took its place (canceled in the wallet, for example). */
  | { status: "failed"; reason: "reverted" | "replaced" };

/** Two blocks, so that a one-block reorganization does not report a payment as failed. */
const OUTCOME_CONFIRMATIONS = 2;
const OUTCOME_TIMEOUT_MS = 30 * 60_000;
const OUTCOME_RETRY_MS = 5000;

/**
 * Follows a transaction `payWithWallet` sent, through the same wallet, until it is in a block, failed,
 * or was replaced (viem's `waitForTransactionReceipt`). It rejects when `signal` aborts or after 30
 * minutes, and asks the wallet nothing more. A transaction the wallet's node does not know stays
 * unanswered, as it may still arrive, and so does one while the wallet is on another chain.
 * This is for the payer's page only: the service alone decides what is credited.
 */
export async function trackPayment(
  wallet: WalletClient | EthereumProvider,
  quote: ClientQuote,
  hash: Hash,
  { signal }: { signal?: AbortSignal } = {},
): Promise<PaymentOutcome> {
  const transfer = quoteTransfer(quote);
  const controller = new AbortController();
  const stopped = new Promise<never>((_, reject) => {
    controller.signal.addEventListener("abort", () => reject(controller.signal.reason as Error), { once: true });
  });
  const unfollow = followSignal(controller, signal);
  const timer = setTimeout(
    () => controller.abort(new WaitForTransactionReceiptTimeoutError({ hash })),
    OUTCOME_TIMEOUT_MS,
  );
  try {
    return await Promise.race([stopped, paymentOutcome(wallet, transfer, hash, controller.signal)]);
  } finally {
    clearTimeout(timer);
    unfollow();
  }
}

/** `trackPayment` without its end: once `signal` aborts, it may never settle. */
async function paymentOutcome(
  wallet: WalletClient | EthereumProvider,
  { chainId, token, to }: TokenTransfer,
  hash: Hash,
  signal: AbortSignal,
): Promise<PaymentOutcome> {
  const provider: EthereumProvider = wallet;
  // Most supported viem versions ignore a signal given to `waitForTransactionReceipt`, and the oldest
  // keep polling after its timeout too. viem polls again only once a request settles, even one that
  // failed, so a request left unanswered ends the polling. The client is not the caller's, as viem
  // shares polling between calls on one client.
  const client = createClient({
    chain: isWalletClient(wallet) ? wallet.chain : undefined,
    transport: custom(
      {
        request: (args: { method: string; params?: unknown }): Promise<unknown> =>
          signal.aborted ? new Promise(() => undefined) : provider.request(args),
      },
      // A WalletClient retries on its own.
      isWalletClient(wallet) ? { retryCount: 0 } : {},
    ),
    ...(isWalletClient(wallet) ? { pollingInterval: wallet.pollingInterval } : {}),
  });
  for (;;) {
    try {
      const { transactionHash } = await waitForTransactionReceipt(client, {
        hash,
        confirmations: OUTCOME_CONFIRMATIONS,
        // None of viem's own: `trackPayment` keeps the time.
        timeout: 0,
      });
      // A wallet switched to another chain can hold the same sender and nonce there: only a receipt
      // that the quote's chain has too says what became of the payment.
      const receipt = await getTransactionReceipt(client, { hash: transactionHash });
      if ((await getChainId(client)) === chainId) {
        if (receipt.status === "reverted") {
          return { status: "failed", reason: "reverted" };
        }
        const replaced = receipt.transactionHash.toLowerCase() !== hash.toLowerCase();
        const paid = parseEventLogs({ abi: erc20Abi, eventName: "Transfer", logs: receipt.logs }).some(
          (log) => isAddressEqual(log.address, token) && isAddressEqual(log.args.to, to),
        );
        return replaced && !paid
          ? { status: "failed", reason: "replaced" }
          : { status: "confirmed", hash: receipt.transactionHash };
      }
    } catch {
      // The wallet's node failed a read, or viem gave up: ask again.
    }
    await new Promise((resolve) => setTimeout(resolve, OUTCOME_RETRY_MS));
  }
}

async function sendTransfer(
  wallet: WalletClient | EthereumProvider,
  transfer: TokenTransfer,
  { asset, decimals, expires_at }: ClientQuote,
): Promise<Hash> {
  const client = isWalletClient(wallet) ? wallet : createWalletClient({ transport: custom(wallet) });
  try {
    const account = client.account ?? (await client.requestAddresses())[0];
    if (account === undefined) {
      throw new WalletError("no_account", "The wallet shared no account");
    }
    await ensureChain(client, transfer.chainId);
    const address = typeof account === "string" ? account : account.address;
    const balance = await tokenBalance(client, transfer.token, address);
    if (balance !== undefined && balance < transfer.amount) {
      const symbol = asset.toUpperCase();
      throw new WalletError(
        "insufficient_balance",
        `Your wallet holds ${formatUnitsGrouped(balance, decimals)} ${symbol}, less than the ` +
          `${formatUnitsGrouped(transfer.amount, decimals)} ${symbol} to pay. Nothing was sent.`,
      );
    }
    // Connecting and switching wait for the payer, who may take longer than the quote.
    if (Date.now() >= expires_at * 1000) {
      throw new WalletError("failed", "The quote closed before the payment was requested. Nothing was sent.");
    }
    return await client.writeContract({
      account,
      chain: knownChain(transfer.chainId) ?? null,
      address: transfer.token,
      abi: erc20Abi,
      functionName: "transfer",
      args: [transfer.to, transfer.amount],
    });
  } catch (error) {
    if (error instanceof WalletError) {
      throw error;
    }
    if (isRejection(error)) {
      throw new WalletError("rejected", "The request was rejected in the wallet", { cause: error });
    }
    throw new WalletError("failed", "The wallet could not send the payment", { cause: error });
  }
}

/**
 * The account's balance of `token`, read through the wallet on its current chain; `undefined` when
 * the wallet cannot read it. The check only spares the payer a reverting transfer, so a wallet that
 * does not serve `eth_call` still pays.
 */
async function tokenBalance(wallet: WalletClient, token: Address, owner: Address): Promise<bigint | undefined> {
  try {
    return await readContract(wallet, { address: token, abi: erc20Abi, functionName: "balanceOf", args: [owner] });
  } catch {
    return undefined;
  }
}

function isWalletClient(wallet: WalletClient | EthereumProvider): wallet is WalletClient {
  return "writeContract" in wallet;
}

async function ensureChain(wallet: WalletClient, chainId: number): Promise<void> {
  if ((await wallet.getChainId()) === chainId) {
    return;
  }
  try {
    await wallet.switchChain({ id: chainId });
  } catch (error) {
    const chain = knownChain(chainId);
    if (!isUnknownChain(error) || chain === undefined) {
      throw isRejection(error)
        ? error
        : new WalletError("wrong_chain", `Switch your wallet to ${networkName(chainId)}`, {
            cause: error,
          });
    }
    await wallet.addChain({ chain });
    if ((await wallet.getChainId()) !== chainId) {
      await wallet.switchChain({ id: chainId });
    }
  }
  if ((await wallet.getChainId()) !== chainId) {
    throw new WalletError("wrong_chain", `Switch your wallet to ${networkName(chainId)}`);
  }
}

function isRejection(error: unknown): boolean {
  return error instanceof BaseError && error.walk((e) => e instanceof UserRejectedRequestError) !== null;
}

/** Whether the wallet does not know the chain (4902). MetaMask Mobile nests that code in an internal
 * error's `data.originalError`, which wagmi's injected connector also unwraps. */
function isUnknownChain(error: unknown): boolean {
  return (
    error instanceof BaseError &&
    error.walk((e) => {
      const nested = (e as { data?: { originalError?: { code?: unknown } } } | null)?.data;
      return e instanceof SwitchChainError || nested?.originalError?.code === SwitchChainError.code;
    }) !== null
  );
}
