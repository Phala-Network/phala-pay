import { generateKeyPairSync, sign } from "node:crypto";
import type { Server } from "node:http";
import type { AddressInfo } from "node:net";
import { afterAll, beforeAll, expect, it, vi } from "vitest";
import { encodePins } from "../src/helpers.js";
import {
  apiKey,
  errorResponse,
  example,
  jsonResponse,
  pins,
  quoteResponse,
  requestUrl,
} from "./merchant-fixtures.js";

// The quickstart's server, sdk/examples/express_quickstart.mjs, over real HTTP; only the service
// it calls is a stand-in.
const { privateKey, publicKey } = generateKeyPairSync("ed25519");
const quote = quoteResponse();
const service = vi.fn<(url: string) => Response>();
const log = vi.spyOn(console, "log").mockImplementation(() => undefined);
vi.spyOn(console, "error").mockImplementation(() => undefined);
const realFetch = globalThis.fetch;
let server: Server;
let origin: string;

beforeAll(async () => {
  const raw = publicKey.export({ format: "der", type: "spki" }).subarray(-32);
  vi.stubEnv("PORT", "0");
  vi.stubEnv("PHALA_PAY_API_KEY", apiKey);
  vi.stubEnv(
    "PHALA_PAY_PINS",
    encodePins({
      ...pins,
      webhook_keys: [{ version: 1, public_key: `whpk_${raw.toString("base64")}` }],
    }),
  );
  vi.stubGlobal("fetch", (input: RequestInfo | URL) => Promise.resolve(service(requestUrl(input))));
  const path = new URL("../../examples/express_quickstart.mjs", import.meta.url).href;
  ({ server } = (await import(path)) as { server: Server });
  if (!server.listening) await new Promise((resolve) => server.once("listening", resolve));
  origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
});

afterAll(() => {
  server.close();
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
});

function topUp(): Promise<Response> {
  return realFetch(`${origin}/topups`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ chain_id: quote.chain_id, asset: quote.asset, idempotency_key: "k-1" }),
  });
}

async function deliver(type: string, deposit: object, tampered = ""): Promise<number> {
  const id = `evt_${"26".repeat(16)}`;
  const object = {
    ...example("Deposit"),
    client_reference_id: "team-42",
    status: "credited",
    amount: 2500,
    amount_refunded: 0,
    amount_reversed: 0,
    ...deposit,
  };
  const body = JSON.stringify({
    id,
    object: "event",
    account: pins.account,
    livemode: false,
    type,
    created: 1,
    actor: "system",
    request: null,
    data: { object },
  });
  const timestamp = String(Math.floor(Date.now() / 1000));
  const signature = sign(null, Buffer.from(`${id}.${timestamp}.${body}`), privateKey);
  const response = await realFetch(`${origin}/webhooks/phala-pay`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "webhook-id": id,
      "webhook-timestamp": timestamp,
      "webhook-signature": `v1a,${signature.toString("base64")}`,
    },
    body: body + tampered,
  });
  return response.status;
}

it("returns the checkout's params, and nothing of an error", async () => {
  service.mockReturnValueOnce(jsonResponse(quote));
  const created = await topUp();
  expect(created.status).toBe(200);
  expect(await created.json()).toEqual({
    clientSecret: quote.client_secret,
    expectedAddress: quote.address,
    apiBase: pins.api_base,
  });
  service.mockReturnValueOnce(errorResponse(400, "asset_not_accepted"));
  const refused = await topUp();
  expect(refused.status).toBe(500);
  expect(await refused.text()).toBe("Internal Server Error");
});

it("credits a deposit once, takes a refund back, and refuses a changed body", async () => {
  log.mockClear();
  expect(await deliver("deposit.credited", {})).toBe(200);
  expect(await deliver("deposit.credited", {})).toBe(200);
  expect(await deliver("deposit.refunded", { amount_refunded: 1000 })).toBe(200);
  expect(await deliver("deposit.credited", {}, " ")).toBe(400);
  expect(log.mock.calls).toEqual([
    ["team-42: 2500 cents, balance 2500"],
    ["team-42: 0 cents, balance 2500"],
    ["team-42: -1000 cents, balance 1500"],
  ]);
});
