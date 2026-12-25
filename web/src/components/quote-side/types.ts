export type QuoteAuthor = 'user' | 'assistant' | 'system';

export interface QuoteItem {
  id: string;
  messageId: string;
  messageLabel: string;
  author: QuoteAuthor;
  text: string;
  edited?: boolean;
  shortened?: boolean;
  createdAt: number;
}

export interface SelectionRect {
  top: number;
  left: number;
  width: number;
  height: number;
}

export interface SelectionSnapshot {
  messageId: string;
  messageLabel: string;
  author: QuoteAuthor;
  text: string;
  shortened?: boolean;
  rect: SelectionRect;
}

export interface MessageRef {
  messageId: string;
  messageLabel: string;
  author: QuoteAuthor;
  text: string;
}

export type QuoteShortcutAction = 'quote' | 'side_question';

export type PromoteMode = 'answer' | 'quote_and_answer';

export interface ToolbarSize {
  width: number;
  height: number;
}

export interface ViewportSize {
  width: number;
  height: number;
}

export interface ToolbarPosition {
  top: number;
  left: number;
  placement: 'above' | 'below';
}

export interface BtwPiece {
  id: string;
  source: string;
  at: string;
  available: boolean;
  text: string;
}

export interface BtwItem {
  id: string;
  question: string;
  answer: string;
  backed: boolean;
  note: string | null;
  unknown_citations: string[];
  snapshot: BtwPiece[];
  provider?: string;
  model: string;
  residency?: string;
  cost_usd?: number;
  cost_source?: string;
  saved?: boolean;
  save_note?: string | null;
  ephemeral?: boolean;
  cut_off?: boolean;
}

export interface SideQuestionItem extends BtwItem {
  /** The excerpt actually sent with this question, if any. */
  quote?: QuoteItem | null;
  /** True when the excerpt had to be shortened to fit the length limit. */
  quoteShortened?: boolean;
}

export interface BtwQuestionResult {
  question: string;
  quoteShortened: boolean;
  quoteOmitted: boolean;
}

export interface BtwModel {
  provider: string;
  model_id: string;
  label: string;
  residency: string;
  endpoint?: string;
}

export interface EphemeralAskResult {
  answer: string;
  model?: string;
  provider?: string;
  residency?: string;
  cost_usd?: number;
  cost_source?: string;
}

export interface KeyboardShortcutLike {
  key: string;
  ctrlKey?: boolean;
  metaKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  isComposing?: boolean;
}
