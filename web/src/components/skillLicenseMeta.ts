// Pure helpers for per-version license tracking and license-change alerts (#41).
// Uses only erasable TypeScript syntax so Node's `--test` can import it directly.

export interface LicenseHistoryEntry {
  version_no: number;
  id: string;
  commit: string;
  license: string;
  license_basis: string;
  state: 'candidate' | 'approved' | 'rejected';
  blocked: boolean;
  created_at: string;
}

export interface LicenseTransition {
  fromVersion: number;
  toVersion: number;
  fromLicense: string;
  toLicense: string;
}

export interface LicenseSummary {
  totalVersions: number;
  distinctLicenses: string[];
  transitions: LicenseTransition[];
  hasChange: boolean;
}

function normLicense(value: string): string {
  return value.trim().toLowerCase();
}

export function hasVersionLicenseChanged(
  changes: { license_changed?: boolean } | null | undefined,
): boolean {
  return changes?.license_changed === true;
}

export interface LicenseChangeNoticeOptions {
  currentVersionNo?: number;
  baselineVersionNo?: number | null;
}

export function formatLicenseChangeNotice(
  current: string,
  previous: string | null | undefined,
  previousBasis?: string | null,
  options?: LicenseChangeNoticeOptions,
): string | null {
  if (!previous) return null;
  const prevTrimmed = previous.trim();
  const currTrimmed = current.trim();
  if (!prevTrimmed || normLicense(prevTrimmed) === normLicense(currTrimmed)) {
    return null;
  }
  const basis = previousBasis?.trim();
  const prevLabel = basis ? `${prevTrimmed} (${basis})` : prevTrimmed;
  if (
    options?.currentVersionNo !== undefined &&
    options.baselineVersionNo != null &&
    options.currentVersionNo < options.baselineVersionNo
  ) {
    return `License differs from the active version (v${options.baselineVersionNo}: ${prevLabel} → this version: ${currTrimmed}).`;
  }
  return `License changed from ${prevLabel} to ${currTrimmed}. Review the updated license before approving or using this version.`;
}

export function formatLicenseBasisChangeNote(
  currentBasis: string,
  previousBasis: string | null | undefined,
  licenseBasisChanged?: boolean,
): string | null {
  if (licenseBasisChanged !== true || !previousBasis) return null;
  const prevTrimmed = previousBasis.trim();
  const currTrimmed = currentBasis.trim();
  if (!prevTrimmed || normLicense(prevTrimmed) === normLicense(currTrimmed)) {
    return null;
  }
  return `License source/basis changed from ${prevTrimmed} to ${currTrimmed}.`;
}

export function summarizeLicenseHistory(
  history: readonly LicenseHistoryEntry[],
): LicenseSummary {
  if (history.length === 0) {
    return {
      totalVersions: 0,
      distinctLicenses: [],
      transitions: [],
      hasChange: false,
    };
  }

  const ordered = [...history].sort((a, b) => a.version_no - b.version_no);
  const seen = new Set<string>();
  const distinctLicenses: string[] = [];
  const transitions: LicenseTransition[] = [];

  for (let i = 0; i < ordered.length; i += 1) {
    const entry = ordered[i];
    const display = entry.license.trim();
    const key = normLicense(display);
    if (!seen.has(key)) {
      seen.add(key);
      distinctLicenses.push(display);
    }
    if (i > 0) {
      const prev = ordered[i - 1];
      const prevDisplay = prev.license.trim();
      if (normLicense(prevDisplay) !== key) {
        transitions.push({
          fromVersion: prev.version_no,
          toVersion: entry.version_no,
          fromLicense: prevDisplay,
          toLicense: display,
        });
      }
    }
  }

  return {
    totalVersions: ordered.length,
    distinctLicenses,
    transitions,
    hasChange: transitions.length > 0,
  };
}
