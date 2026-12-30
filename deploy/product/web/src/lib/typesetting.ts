/**
 * The runs of copy that read as one unit, each kept on one line (`whitespace-nowrap`, or
 * `.unbroken` in rendered markdown): a name ("Phala Pay", "Phala Cloud", "@phala/pay-react",
 * "phala-pay", "--pp-color-text"), a name or a range that ends in a number ("ERC-20", "Apache-2.0",
 * "1–128"; browsers may otherwise break after a hyphen), and a number with its unit or symbol
 * ("~7 s", "80 PHA", "30 seconds"). Everything else breaks where the line ends, an ordinary
 * hyphenated word after its hyphen too, and so does a unit longer than
 * LONGEST_UNBROKEN, which a narrow column (a comparison's cell on a phone) cannot hold on one line.
 */
const UNITS = /(@[\p{L}\p{N}-]+\/[\p{L}\p{N}-]+|(?<![\p{L}\p{N}-])--[\p{L}\p{N}-]+|\bphala-pay\b|[~$]?[\p{L}\p{N}.$]+(?:[-–]\$?\d+(?:\.\d+)*)+(?![\p{L}\p{N}])|Phala (?:Pay|Cloud)|~?\$?\d[\d,.]*\s(?:s|ms|min|h|%|(?:second|minute|hour|day)s?|PHA|USDC|USDT|ETH)(?![\p{L}\p{N}]))/u;

/** The longest run kept on one line: 16 characters fit the narrowest column the site sets text in. */
export const LONGEST_UNBROKEN = 16;
/**
 * The longest inline code kept on one line in running text: an identifier such as
 * `asset_not_accepted` reads as two tokens when it breaks at its underscore. Longer code still
 * breaks where it divides.
 */
export const LONGEST_UNBROKEN_CODE = 32;

/**
 * `text` split around its units: the parts at odd indices are units (none longer than
 * LONGEST_UNBROKEN), the rest the text between.
 */
export function splitUnits(text: string): string[] {
  const parts = text.split(UNITS);
  const result: string[] = [parts[0] ?? ""];
  for (let index = 1; index < parts.length; index += 2) {
    const unit = parts[index] ?? "";
    const after = parts[index + 1] ?? "";
    if (unit.length <= LONGEST_UNBROKEN) result.push(unit, after);
    else result.push(`${result.pop() ?? ""}${unit}${after}`);
  }
  return result;
}

/**
 * An identifier or a URL (`payment_settings_unconfirmed`, `/v1/quotes/{id}`) in the parts it may
 * break between: after each run of separators (`_`, `.`, `/`, `:`, `?`, `&`, `=`, `-`, `,`, `|`)
 * that follows a character of the name (not a leading `--` or `/`), and in a long camel-case name
 * (`TopupDeliveredCreditSanctioned`) before each capital. Joined, the parts are the text.
 */
export function splitIdentifier(text: string): string[] {
  return text.split(/(?<=[^_./:?&=,|-][_./:?&=,|-]+)(?=[^_./:?&=,|-])|(?<=[a-z]{3})(?=[A-Z][a-z])/);
}

/**
 * `text` with typographic quotes and apostrophes ("don't" → “don’t”): a mark after a space, an opening
 * bracket, or a dash opens, any other closes. `before` is the character before the text, where it
 * follows an inline element (`code`'s), or "" at the start of a block.
 */
export function smartQuotes(text: string, before = ""): string {
  return text.replace(/["']/g, (mark, index: number) => {
    const previous = index === 0 ? before : text[index - 1] ?? "";
    const opens = previous === "" || /[\s([{—–/“‘]/.test(previous);
    return mark === '"' ? (opens ? "“" : "”") : opens ? "‘" : "’";
  });
}
