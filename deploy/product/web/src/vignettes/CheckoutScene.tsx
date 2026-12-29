import { CheckoutRoot, MethodTabs, OptionPicker, SampleQr, Status, Summary } from "./checkout.js";
import { Scene, Window } from "./parts.js";

/** The payment element before and after the customer submits: choose a token, then pay by QR code. A phone shows the second. */
export function CheckoutScene() {
  return (
    <Scene label="Example checkout. First the customer chooses USDC on Base and presses Pay $25.00 in USDC. Then the checkout shows a QR code, a countdown, and tabs for wallet, QR code, and manual payment."
      className="grid items-stretch gap-5 sm:grid-cols-2">
      <Window title="Choose" className="max-sm:hidden">
        <CheckoutRoot className="flex h-full flex-col p-4 sm:p-5">
          <div className="flex flex-col gap-4">
            <div className="pp-select">
              <span className="pp-select__label">Amount</span>
              <span className="pp-select__trigger"><span className="tabular-nums">$25.00</span></span>
            </div>
            <OptionPicker />
          </div>
          <span className="pp-button mt-5"><span>Pay $25.00 in USDC</span></span>
          <p className="pp-message mt-3 text-center">Your page, your theme.</p>
        </CheckoutRoot>
      </Window>
      <Window title="Pay">
        <CheckoutRoot className="p-4 sm:p-5">
          <Summary />
          <Status countdown="14:52">Waiting for your payment</Status>
          <MethodTabs selected="QR code" />
          <div className="pp-qr"><SampleQr /><p className="pp-qr__caption">Scan with your wallet app.</p></div>
        </CheckoutRoot>
      </Window>
    </Scene>
  );
}
