export const HEAD_BINDING_NOTE =
  'Approving binds this request to the current git commit (HEAD) only. Uncommitted file edits made after approval will not stop it.';

const HEAD_BINDING_SUFFIX =
  / @ HEAD (?:[0-9a-f]{12}|\(no commits yet\))(?: \(commit only; uncommitted edits not bound\))?$/;

export function hasHeadBinding(summary: string): boolean {
  return HEAD_BINDING_SUFFIX.test(summary);
}
