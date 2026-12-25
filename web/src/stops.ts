// Stop for a reply that is not streamed: the page names the run, and asks the
// gateway to end it by that name (docs/stop.md).

export type StopAnswer = 'stopped' | 'finished' | 'stopping' | 'failed';

/** The stop's answer was lost: the page does not know whether it arrived. */
export const STOP_FAILED = 'Could not confirm the stop. It may still be running. You can press Stop again.';
export const NOTHING_SENT = 'Stopped. Nothing was sent.';

export const stopFailed = (paid: boolean): string =>
  paid ? `${STOP_FAILED} The provider may still bill this call.` : STOP_FAILED;

export function stoppedNote(paid: boolean): string {
  return paid
    ? 'Stopped. What was already used stays counted; the provider may still bill this call.'
    : 'Stopped. TOOL ended the request. The local model may need a moment to stop.';
}

/** A team run whose answer was lost or could not be read. */
export const TEAM_LOST = 'The connection was lost. The team run may still be going, and paid calls may be billed.';

/** For a notice that already speaks of the bill. */
export const STILL_RUNNING = 'It may still be running.';

/** Said with a lost connection: the gateway may have gone on. */
export const MAY_STILL_RUN = 'It may still be running, and a paid model may still bill its call.';

/** For bots and channels, where the page does not know which model answers. */
export const BOT_STOP_FAILED = `${STOP_FAILED} A paid model may still bill its call.`;

const COUNTED = 'What was already used stays counted.';
export const BOT_STOPPED = `Stopped. Your message was sent; this bot did not reply. ${COUNTED}`;
export const HANDOFF_STOPPED = `Stopped. The task was handed off; the bot did not reply. ${COUNTED}`;
export const CHANNEL_STOPPED = `Stopped. Your message was posted. Replies already shown stay; no other bot will reply. ${COUNTED}`;

export const TEAM_STOPPED = `Stopped. No result was kept. Calls already made stay counted.`;

/** The reply of a request that was stopped. */
export const isStoppedReply = (status: number, data: unknown): boolean =>
  status === 409 && (data as { stopped?: unknown } | null)?.stopped === true;

/** 128 random bits, as hex. */
export function newRunId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

async function askStop(id: string): Promise<StopAnswer> {
  try {
    const res = await fetch(`/api/stops/${id}`, { method: 'POST' });
    const state = res.ok ? (await res.json())?.state : null;
    return state === 'stopped' || state === 'finished' || state === 'stopping' ? state : 'failed';
  } catch {
    return 'failed';
  }
}

const pause = () => new Promise<void>((done) => setTimeout(done, 1000));

/** One request that the Stop button can end. */
export class Run {
  readonly id = newRunId();
  private sent = false;
  private done = false;

  /** True once the page has its outcome: a later reply is not shown. */
  get over(): boolean {
    return this.done;
  }

  /** The headers for the request itself. Ask for them only when sending it. */
  headers(): Record<string, string> {
    this.sent = true;
    return { 'x-run-id': this.id };
  }

  /** The request's own reply, or its failure, has arrived. */
  finish(): void {
    this.done = true;
  }

  /**
   * Stops the run and says how that ended. `unsent`: it had not left the page,
   * and must not be sent now. `finished`: it answered first, and the answer is
   * on its way. `null`: the request's own reply arrived meanwhile and says it.
   */
  async stop(onStopping: () => void, wait = pause): Promise<'unsent' | 'stopped' | 'finished' | 'failed' | null> {
    if (this.done) return null;
    if (!this.sent) {
      this.done = true;
      return 'unsent';
    }
    onStopping();
    for (;;) {
      const answer = await askStop(this.id);
      if (this.over) return null;
      if (answer !== 'stopping') {
        if (answer === 'stopped') this.done = true;
        return answer;
      }
      await wait();
      if (this.over) return null;
    }
  }
}
