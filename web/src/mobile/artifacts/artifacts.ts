import { onPaired, onSignOut } from '../shell/reach.ts';

export type ArtifactKind = 'doc' | 'deck' | 'note';

export interface ArtifactAttribution {
  actorKind: 'user' | 'model';
  label: string;
  residency: 'local' | 'cloud' | 'unknown';
}

export interface ArtifactVersion {
  version: number;
  content: string;
  createdAt: string;
  note: string;
  attribution: ArtifactAttribution;
}

export interface Artifact {
  id: string;
  kind: ArtifactKind;
  title: string;
  currentVersion: number;
  versions: ArtifactVersion[];
  createdAt: string;
  updatedAt: string;
  createdBy: ArtifactAttribution;
  lastEditedBy: ArtifactAttribution;
  templateId: string | null;
}

export interface ArtifactDraft {
  text: string;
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

export const UNSAVED_WARNING_COPY = 'Not saved by TOOL. Gone when the page reloads, the phone closes it or this device is paired again. Export to keep it.';

export const USER_LOCAL_ATTRIBUTION: ArtifactAttribution = {
  actorKind: 'user',
  label: 'You',
  residency: 'local',
};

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

export function formatAttribution(attr: ArtifactAttribution): string {
  if (attr.actorKind === 'user') {
    return `${attr.label} (${attr.residency === 'local' ? 'local editor' : attr.residency})`;
  }
  const where = attr.residency === 'local' ? 'local' : attr.residency === 'cloud' ? 'cloud' : 'unknown';
  return `Model: ${attr.label} (${where})`;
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

let idCounter = 0;

function nextArtifactId(): string {
  idCounter += 1;
  return `art-${Date.now().toString(36)}-${idCounter}`;
}

export function createArtifact(options: {
  templateId?: string | null;
  kind: ArtifactKind;
  title: string;
  outline: string;
  attribution?: ArtifactAttribution;
  now?: string;
}): Artifact {
  const now = options.now ?? new Date().toISOString();
  const attribution = options.attribution ?? USER_LOCAL_ATTRIBUTION;
  const template = options.templateId ? TEMPLATES.find((t) => t.id === options.templateId) ?? null : null;
  const resolvedKind = template ? template.kind : options.kind;
  const resolvedTitle = options.title.trim() || template?.defaultTitle || `Untitled ${kindLabel(resolvedKind)}`;
  const outline = options.outline.trim();
  const content = template ? template.scaffold(resolvedTitle, outline) : blankContent(resolvedKind, resolvedTitle, outline);

  return {
    id: nextArtifactId(),
    kind: resolvedKind,
    title: resolvedTitle,
    currentVersion: 1,
    versions: [
      {
        version: 1,
        content,
        createdAt: now,
        note: template ? `Created from ${template.name} template` : `Created blank ${kindLabel(resolvedKind).toLowerCase()}`,
        attribution,
      },
    ],
    createdAt: now,
    updatedAt: now,
    createdBy: attribution,
    lastEditedBy: attribution,
    templateId: template?.id ?? null,
  };
}

export function currentContent(artifact: Artifact): string {
  return artifact.versions.find((v) => v.version === artifact.currentVersion)?.content ?? '';
}

export function saveNewVersion(
  artifact: Artifact,
  options: {
    content: string;
    note?: string;
    attribution?: ArtifactAttribution;
    now?: string;
  },
): Artifact {
  const now = options.now ?? new Date().toISOString();
  const attribution = options.attribution ?? USER_LOCAL_ATTRIBUTION;
  const nextVersion = artifact.currentVersion + 1;
  const entry: ArtifactVersion = {
    version: nextVersion,
    content: options.content,
    createdAt: now,
    note: options.note?.trim() || `Edited v${nextVersion}`,
    attribution,
  };
  return {
    ...artifact,
    currentVersion: nextVersion,
    versions: [entry, ...artifact.versions],
    updatedAt: now,
    lastEditedBy: attribution,
  };
}

export function restoreVersion(
  artifact: Artifact,
  targetVersion: number,
  attribution: ArtifactAttribution = USER_LOCAL_ATTRIBUTION,
  now?: string,
): Artifact {
  const found = artifact.versions.find((v) => v.version === targetVersion);
  if (!found) return artifact;
  return saveNewVersion(artifact, {
    content: found.content,
    note: `Restored from v${targetVersion}`,
    attribution,
    now,
  });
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

export function buildExportMarkdown(artifact: Artifact, overrideContent?: string): string {
  const hasOverride = overrideContent !== undefined && overrideContent !== currentContent(artifact);
  const body = (overrideContent !== undefined ? overrideContent : currentContent(artifact)).trimEnd();
  const title = sanitizeCommentField(artifact.title);
  const attr = sanitizeCommentField(formatAttribution(artifact.lastEditedBy));
  const versionLabel = hasOverride ? `v${artifact.currentVersion} + unsaved edits` : `v${artifact.currentVersion}`;
  const meta = `<!-- ${title} | ${kindLabel(artifact.kind)} | ${versionLabel} | Last edited by: ${attr} -->`;
  return `${meta}\n\n${body}\n`;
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

export function isArtifactDraftDirty(artifact: Artifact, draft: ArtifactDraft | undefined): boolean {
  if (!draft) return false;
  return draft.text !== currentContent(artifact) || draft.note.trim().length > 0;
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

/**
 * In-memory session store so user artifacts and unsaved drafts survive tab switches
 * and sheet closes without storing any document titles or text in localStorage.
 */
let sessionArtifacts: Artifact[] = [];
const artifactDrafts = new Map<string, ArtifactDraft>();
const exportedVersions = new Map<string, number>();
let composerDraft: ComposerDraft | null = null;

// A sign-out leaves documents and drafts, so that they can still be exported.
// A new pairing may be another owner's: then they go.
let signedOutSince = false;
onSignOut(() => {
  signedOutSince = true;});
onPaired(() => {
  signedOutSince = false;
  sessionArtifacts = [];
  artifactDrafts.clear();
  exportedVersions.clear();
  composerDraft = null;
});

/** Signed out, and not paired again since. */
export const isSignedOut = () => signedOutSince;
export const SIGNED_OUT_COPY = 'Not signed in. Unsaved documents are still here: export them before you pair this device again, which erases them.';

export function getSessionArtifacts(): Artifact[] {
  return sessionArtifacts;
}

export function setSessionArtifacts(next: Artifact[]): void {
  sessionArtifacts = next;
}

/** Append to the latest in-memory list so async operations never overwrite concurrent saves. */
export function addArtifactToSession(artifact: Artifact): Artifact[] {
  sessionArtifacts = [artifact, ...sessionArtifacts];
  return sessionArtifacts;
}

export function updateArtifactInSession(updated: Artifact): Artifact[] {
  sessionArtifacts = sessionArtifacts.map((a) => (a.id === updated.id ? updated : a));
  return sessionArtifacts;
}

export function getArtifactDraft(artifactId: string): ArtifactDraft | undefined {
  return artifactDrafts.get(artifactId);
}

export function setArtifactDraft(artifactId: string, draft: ArtifactDraft): void {
  artifactDrafts.set(artifactId, draft);
}

export function clearArtifactDraft(artifactId: string): void {
  artifactDrafts.delete(artifactId);
}

export function getComposerDraft(): ComposerDraft | null {
  return composerDraft;
}

export function setComposerDraft(draft: ComposerDraft): void {
  composerDraft = draft;
}

export function clearComposerDraft(): void {
  composerDraft = null;
}

export function markArtifactExported(artifactId: string, version: number): void {
  exportedVersions.set(artifactId, version);
}

export function hasUnexportedWork(artifacts: Artifact[] = sessionArtifacts): boolean {
  if (isComposerDraftDirty(composerDraft)) return true;
  for (const art of artifacts) {
    if (isArtifactDraftDirty(art, artifactDrafts.get(art.id))) return true;
    if (exportedVersions.get(art.id) !== art.currentVersion) return true;
  }
  return false;
}

let beforeUnloadRegistered = false;

/**
 * Register the leave confirmation once at module level so navigating away from
 * the Artifacts screen (e.g. to Home or More) still warns before a reload.
 */
export function ensureBeforeUnloadListener(): void {
  if (beforeUnloadRegistered) return;
  if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') return;
  beforeUnloadRegistered = true;
  window.addEventListener('beforeunload', (e: BeforeUnloadEvent) => {
    if (hasUnexportedWork(sessionArtifacts)) {
      e.preventDefault();
    }
  });
}

ensureBeforeUnloadListener();
