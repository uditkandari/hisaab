// Pure integer minor-unit formatting and parsing (zero IEEE-754 float math!).

export function currencyExponent(code: string): number {
  if (code === "JPY" || code === "KRW") return 0;
  if (code === "KWD" || code === "BHD") return 3;
  return 2;
}

export function currencySymbol(code: string): string {
  switch (code) {
    case "USD":
      return "$";
    case "EUR":
      return "€";
    case "INR":
      return "₹";
    case "JPY":
      return "¥";
    case "KWD":
      return "KD ";
    default:
      return `${code} `;
  }
}

/**
 * Parses a decimal string such as "100.00" or "33.5" into an exact integer
 * minor-unit number without ever using floating-point arithmetic.
 */
export function parseMajorToMinor(raw: string, exponent: number): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const negative = trimmed.startsWith("-");
  const unsigned = negative ? trimmed.slice(1) : trimmed;
  if (!/^\d+(\.\d+)?$/.test(unsigned)) return null;

  const [wholeStr, fracStr = ""] = unsigned.split(".");
  if (fracStr.length > exponent) return null;
  const paddedFrac = fracStr.padEnd(exponent, "0");
  const combined = wholeStr + paddedFrac;
  const value = Number(BigInt(combined));
  if (!Number.isSafeInteger(value)) return null;
  return negative ? -value : value;
}

export function formatMinor(minor: number, currency: string, exponent?: number): string {
  const exp = exponent ?? currencyExponent(currency);
  const sym = currencySymbol(currency);
  const isNeg = minor < 0;
  const abs = Math.abs(Math.trunc(minor));

  if (exp === 0) {
    return `${isNeg ? "-" : ""}${sym}${abs.toLocaleString("en-US")}`;
  }
  const divisor = 10 ** exp;
  const whole = Math.floor(abs / divisor);
  const frac = String(abs % divisor).padStart(exp, "0");
  return `${isNeg ? "-" : ""}${sym}${whole.toLocaleString("en-US")}.${frac}`;
}

export function formatSignedMinor(minor: number, currency: string): string {
  if (minor > 0) return `+${formatMinor(minor, currency)}`;
  return formatMinor(minor, currency);
}

export function newIdempotencyKey(): string {
  return crypto.randomUUID();
}
