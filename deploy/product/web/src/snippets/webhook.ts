import {
  PhalaPay,
  SignatureVerificationError as BadSignature,
  type Deposit,
} from "@phala/pay-server";

const pay = PhalaPay.fromEnv();

export async function webhook(
  request: Request,
  apply: (deposit: Deposit) => Promise<void>,
) {
  const body = await request.text();
  const { headers } = request;
  try {
    const { deposit } =
      await pay.webhooks.constructEvent(
        body, headers,
      );
    if (deposit) await apply(deposit);
    return new Response();
  } catch (error) {
    if (!(error instanceof BadSignature))
      throw error; // delivered again
    return new Response("", { status: 400 });
  }
}
