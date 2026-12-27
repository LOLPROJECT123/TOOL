export type ArtifactKind = 'doc' | 'deck' | 'note';

/** A new document, as it is sent to TOOL. */
export interface NewDocument {
  kind: ArtifactKind;
  title: string;
  content: string;
  note: string;
}

export interface ComposerDraft {
  templateId: string;
  kind: ArtifactKind;
  title: string;
  titleEdited: boolean;
  outline: string;
  alsoStartChat: boolean;
}

export interface ArtifactTemplate {
  id: string;
  kind: ArtifactKind;
  name: string;
  summary: string;
  defaultTitle: string;
  scaffold: (title: string, outline: string) => string;
}

export interface DiffLine {
  type: 'same' | 'added' | 'removed';
  text: string;
}

/** Said only about words that TOOL does not have yet. */
export const UNSAVED_WARNING_COPY =
  'Unsaved changes are not saved by TOOL. They are gone when the page reloads or the phone closes it.';
export const COMPOSER_COPY = 'TOOL saves the document when you press Create. Until then these words are not saved.';

export const TEMPLATES: ArtifactTemplate[] = [
  {
    id: 'doc-brief',
    kind: 'doc',
    name: 'Doc Brief',
    summary: 'Goal, context, plan, and open questions.',
    defaultTitle: 'Project Brief',
    scaffold: (title, outline) => `# ${title}

## Goal
${outline || 'Describe the outcome this document supports.'}

## Context
- What is happening today?
- Who is affected?

## Plan
1. First milestone
2. Next milestone
3. Review criteria

## Open Questions
- What still needs a decision?
`,
  },
  {
    id: 'deck-pitch',
    kind: 'deck',
    name: 'Slide Deck',
    summary: 'Five structured slides separated by rules.',
    defaultTitle: 'Project Deck',
    scaffold: (title, outline) => `# Slide 1 — ${title}
${outline || 'One-sentence summary of the topic.'}

---

## Slide 2 — Problem
- What problem are we solving?
- Why does it matter now?

---

## Slide 3 — Approach
- Core idea
- Key trade-offs

---

## Slide 4 — Plan
1. Step one
2. Step two
3. Step three

---

## Slide 5 — Next Steps
- Decisions needed
- Owner and target date
`,
  },
  {
    id: 'note-checklist',
    kind: 'note',
    name: 'Checklist',
    summary: 'Practical launch or review checklist.',
    defaultTitle: 'Launch Checklist',
    scaffold: (title, outline) => `# ${title}

${outline ? `${outline}\n` : ''}## Before starting
- [ ] Confirm scope and owner
- [ ] Verify local backup or branch

## Core checks
- [ ] Main flow works end to end
- [ ] Error states use plain language
- [ ] No sensitive data stored locally

## Ready to share
- [ ] Summary reviewed
- [ ] Next steps noted
`,
  },
  {
    id: 'doc-adr',
    kind: 'doc',
    name: 'ADR',
    summary: 'Architecture Decision Record with trade-offs.',
    defaultTitle: 'ADR: Decision Title',
    scaffold: (title, outline) => `# ${title}

## Status
Proposed

## Context
${outline || 'Describe the technical or product constraints forcing this decision.'}

## Decision
State the chosen option clearly.

## Consequences
- **Benefits:** ...
- **Trade-offs:** ...
- **Follow-ups:** ...
`,
  },
  {
    id: 'doc-spec',
    kind: 'doc',
    name: 'Feature Spec',
    summary: 'Requirements, scope boundaries, and verification.',
    defaultTitle: 'Feature Spec',
    scaffold: (title, outline) => `# ${title}

## Summary
${outline || 'Plain-language overview of what this feature should do.'}

## Requirements
- Requirement 1
- Requirement 2

## Out of Scope
- List what is intentionally left out.

## Verification
- How will we know it works?
`,
  },
];

export function kindLabel(kind: ArtifactKind): string {
  if (kind === 'deck') return 'Deck';
  if (kind === 'note') return 'Note';
  return 'Doc';
}

export function blankContent(kind: ArtifactKind, title: string, outline: string): string {
  const safeTitle = title.trim() || `Untitled ${kindLabel(kind)}`;
  if (kind === 'deck') {
    return `# Slide 1 — ${safeTitle}\n${outline.trim() || 'Opening point.'}\n\n---\n\n## Slide 2 — Details\n- Key point\n`;
  }
  if (kind === 'note') {
    return `# ${safeTitle}\n\n${outline.trim() || '- First note'}\n`;
  }
  return `# ${safeTitle}\n\n${outline.trim() || 'Start writing here.'}\n`;
}

/** What the composer's words make. */
export function newDocument(draft: ComposerDraft): NewDocument {
  const template = TEMPLATES.find((t) => t.id === draft.templateId) ?? null;
  const kind = template ? template.kind : draft.kind;
  const title = draft.title.trim() || template?.defaultTitle || `Untitled ${kindLabel(kind)}`;
  const outline = draft.outline.trim();
  return {
    kind,
    title,
    content: template ? template.scaffold(title, outline) : blankContent(kind, title, outline),
    note: template ? `Created from ${template.name} template` : `Created blank ${kindLabel(kind).toLowerCase()}`,
  };
}

/** Simple line-level diff comparing `oldText` to `newText`. */
export function computeLineDiff(oldText: string, newText: string): DiffLine[] {
  const oldLines = oldText.split('\n');
  const newLines = newText.split('\n');
  const m = oldLines.length;
  const n = newLines.length;

  // Guard against huge inputs in mobile memory.
  if (m * n > 250000) {
    return [
      ...oldLines.map((text): DiffLine => ({ type: 'removed', text })),
      ...newLines.map((text): DiffLine => ({ type: 'added', text })),
    ];
  }

  const dp: number[][] = Array.from({ length: m + 1 }, () => new Array<number>(n + 1).fill(0));
  for (let i = m - 1; i >= 0; i -= 1) {
    for (let j = n - 1; j >= 0; j -= 1) {
      if (oldLines[i] === newLines[j]) dp[i][j] = dp[i + 1][j + 1] + 1;
      else dp[i][j] = Math.max(dp[i + 1][j], dp[i][j + 1]);
    }
  }

  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < m && j < n) {
    if (oldLines[i] === newLines[j]) {
      out.push({ type: 'same', text: oldLines[i] });
      i += 1;
      j += 1;
    } else if (dp[i + 1][j] >= dp[i][j + 1]) {
      out.push({ type: 'removed', text: oldLines[i] });
      i += 1;
    } else {
      out.push({ type: 'added', text: newLines[j] });
      j += 1;
    }
  }
  while (i < m) {
    out.push({ type: 'removed', text: oldLines[i] });
    i += 1;
  }
  while (j < n) {
    out.push({ type: 'added', text: newLines[j] });
    j += 1;
  }
  return out;
}

function sanitizeCommentField(value: string): string {
  return value.replaceAll('-->', '- - >').replace(/[\r\n]+/g, ' ').trim();
}

export function buildExportMarkdown(
  doc: { title: string; kind: ArtifactKind; version: number },
  content: string,
  /** `null`: not named, as for words typed over an older version. */
  savedByName: string | null,
  unsaved: boolean,
): string {
  const title = sanitizeCommentField(doc.title);
  const by = savedByName === null ? '' : ` | Last saved by: ${sanitizeCommentField(savedByName)}`;
  const versionLabel = unsaved ? `v${doc.version} + unsaved edits` : `v${doc.version}`;
  const meta = `<!-- ${title} | ${kindLabel(doc.kind)} | ${versionLabel}${by} -->`;
  return `${meta}\n\n${content.trimEnd()}\n`;
}

export function safeFileSlug(title: string): string {
  const slug = title
    .normalize('NFKC')
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 48);
  return slug || 'artifact';
}

export function slideCount(content: string): number {
  return content.split(/^\s*---\s*$/m).length;
}

export function applyTemplateToComposer(draft: ComposerDraft, templateId: string): ComposerDraft {
  const tpl = TEMPLATES.find((t) => t.id === templateId);
  if (!tpl) {
    return {
      ...draft,
      templateId,
      title: draft.titleEdited ? draft.title : '',
    };
  }
  return {
    ...draft,
    templateId,
    kind: tpl.kind,
    title: draft.titleEdited ? draft.title : tpl.defaultTitle,
  };
}

export function isComposerDraftDirty(draft: ComposerDraft | null): boolean {
  if (!draft) return false;
  return draft.outline.trim().length > 0 || (draft.titleEdited && draft.title.trim().length > 0);
}

/** The composer's words, in memory only, so that closing the sheet keeps them. */
let composerDraft: ComposerDraft | null = null;

export function getComposerDraft(): ComposerDraft | null {
  return composerDraft;
}

export function setComposerDraft(draft: ComposerDraft): void {
  composerDraft = draft;
}

export function clearComposerDraft(): void {
  composerDraft = null;
}
