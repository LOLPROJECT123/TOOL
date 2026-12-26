// Local Only and Airplane Mode can be turned in another window or on another
// device while a page is away. A page that shows either of them, or sends by
// what it read, takes them as unknown and reads them again when it is back.

/** Calls `look` each time the page is shown or comes to the front. Gives the way to stop. */
export function onShownAgain(look: () => void): () => void {
  const back = () => {
    if (globalThis.document?.visibilityState === 'visible') look();
  };
  globalThis.document?.addEventListener?.('visibilitychange', back);
  globalThis.window?.addEventListener?.('focus', back);
  return () => {
    globalThis.document?.removeEventListener?.('visibilitychange', back);
    globalThis.window?.removeEventListener?.('focus', back);
  };
}
