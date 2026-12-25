/**
 * Pure, zero-DOM-dependency WCAG 2.2 AA audit helpers.
 * Safe to import from both browser code and Node unit tests.
 */

export const MIN_TOUCH_TARGET_PX = 44;
export const WCAG_AA_NORMAL_TEXT_RATIO = 4.5;
export const WCAG_AA_LARGE_TEXT_RATIO = 3.0;

function parseHexColor(hex: string): [number, number, number] | null {
  if (typeof hex !== 'string') return null;
  const trimmed = hex.trim().replace(/^#/, '');

  let expanded: string;
  if (/^[0-9a-fA-F]{3}$/.test(trimmed)) {
    expanded =
      trimmed[0] +
      trimmed[0] +
      trimmed[1] +
      trimmed[1] +
      trimmed[2] +
      trimmed[2];
  } else if (/^[0-9a-fA-F]{6}$/.test(trimmed)) {
    expanded = trimmed;
  } else {
    return null;
  }

  const r = Number.parseInt(expanded.slice(0, 2), 16);
  const g = Number.parseInt(expanded.slice(2, 4), 16);
  const b = Number.parseInt(expanded.slice(4, 6), 16);
  return [r, g, b];
}

function channelLuminance(value: number): number {
  const srgb = value / 255;
  return srgb <= 0.03928 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
}

function relativeLuminance(rgb: [number, number, number]): number {
  const [r, g, b] = rgb;
  return 0.2126 * channelLuminance(r) + 0.7152 * channelLuminance(g) + 0.0722 * channelLuminance(b);
}

/**
 * Computes the WCAG 2.x contrast ratio between two hex colors (e.g. `#1f1f1f`, `#fff`).
 * Returns `null` if either color string is not a valid 3- or 6-digit hex color.
 */
export function contrastRatio(hexFg: string, hexBg: string): number | null {
  const fg = parseHexColor(hexFg);
  const bg = parseHexColor(hexBg);
  if (!fg || !bg) return null;

  const l1 = relativeLuminance(fg);
  const l2 = relativeLuminance(bg);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

/**
 * Returns `true` if `hexFg` against `hexBg` meets WCAG 2.2 AA contrast:
 * - `>= 4.5:1` for normal text
 * - `>= 3.0:1` for large text or UI components (`largeText = true`)
 */
export function meetsWcagAA(hexFg: string, hexBg: string, largeText = false): boolean {
  const ratio = contrastRatio(hexFg, hexBg);
  if (ratio === null) return false;
  const threshold = largeText ? WCAG_AA_LARGE_TEXT_RATIO : WCAG_AA_NORMAL_TEXT_RATIO;
  return ratio >= threshold;
}

export interface HeadingOrderIssue {
  readonly index: number;
  readonly level: number;
  readonly previousLevel: number | null;
  readonly reason: 'invalid-level' | 'skipped-level';
  readonly message: string;
}

export interface HeadingOrderResult {
  readonly ok: boolean;
  readonly issues: readonly HeadingOrderIssue[];
}

/**
 * Checks a document/view heading outline (array of heading levels 1..6) for skipped
 * levels (e.g. `h1 -> h3`) or invalid levels outside 1..6.
 */
export function checkHeadingOrder(levels: readonly number[]): HeadingOrderResult {
  const issues: HeadingOrderIssue[] = [];
  let previousValidLevel: number | null = null;

  for (let index = 0; index < levels.length; index += 1) {
    const level = levels[index];
    if (!Number.isInteger(level) || level < 1 || level > 6) {
      issues.push({
        index,
        level,
        previousLevel: previousValidLevel,
        reason: 'invalid-level',
        message: `Heading level ${String(level)} at index ${index} must be an integer between 1 and 6.`,
      });
      continue;
    }

    if (previousValidLevel !== null && level > previousValidLevel + 1) {
      issues.push({
        index,
        level,
        previousLevel: previousValidLevel,
        reason: 'skipped-level',
        message: `Heading level jumped from h${previousValidLevel} to h${level} at index ${index}.`,
      });
    }

    previousValidLevel = level;
  }

  return { ok: issues.length === 0, issues };
}

/**
 * Checks whether an interactive element meets the minimum 44x44px touch target size.
 */
export function meetsTouchTarget(widthPx: number, heightPx: number): boolean {
  if (
    typeof widthPx !== 'number' ||
    typeof heightPx !== 'number' ||
    !Number.isFinite(widthPx) ||
    !Number.isFinite(heightPx)
  ) {
    return false;
  }
  return widthPx >= MIN_TOUCH_TARGET_PX && heightPx >= MIN_TOUCH_TARGET_PX;
}

export interface AccessibleNameProps {
  readonly text?: string;
  readonly ariaLabel?: string;
  readonly ariaLabelledBy?: string;
}

/**
 * Returns `true` if a control provides a non-empty accessible name via visible text,
 * `aria-label`, or `aria-labelledby`.
 */
export function hasAccessibleName(props: AccessibleNameProps): boolean {
  const candidates = [props.text, props.ariaLabel, props.ariaLabelledBy];
  return candidates.some((value) => typeof value === 'string' && value.trim().length > 0);
}
