import { Component, Suspense } from 'react';
import type { ReactNode } from 'react';
import type { MobileEntry } from './entries';

class Failed extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  render() {
    return this.state.failed ? (
      <p className="m-problem" role="alert">
        This screen could not be opened. Reload to try again.
      </p>
    ) : (
      this.props.children
    );
  }
}

/** A later screen, loaded when first opened. Its failure stays inside it. */
export function ScreenHost({ entry, itemId, openChat }: { entry: MobileEntry; itemId: string | null; openChat?: (id: string) => void }) {
  return (
    <div className="m-scroll">
      <Failed key={entry.id}>
        <Suspense fallback={<p>Loading…</p>}>
          <entry.Component itemId={itemId} openChat={openChat} />
        </Suspense>
      </Failed>
    </div>
  );
}
