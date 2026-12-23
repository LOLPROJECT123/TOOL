export { DesktopParityHub, type DesktopParityHubProps } from './DesktopParityHub.tsx';
export { getDesktopParityRegistry } from './discover.ts';
export {
  CANONICAL_SLOTS,
  EXCLUDED_MOBILE_IDS,
  buildParitySlots,
  filterParitySlots,
  getAvailableSlots,
  getUnavailableSlots,
  nextNavIndex,
  readEntries,
  readRecents,
  resolveInitialSlotId,
  summarizeAvailability,
  type AvailabilitySummary,
  type CanonicalSlotDef,
  type Found,
  type MobileEntry,
  type ParityRegistry,
  type ParitySlot,
  type Recent,
  type ScreenProps,
} from './registry.ts';
