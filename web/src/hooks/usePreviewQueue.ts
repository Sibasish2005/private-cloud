export const MAX_CONCURRENT_PREVIEWS = 2;

export class PreviewQueue {
  private active = 0;
  private readonly maxConcurrent: number;
  private readonly waiters: Array<{
    resolve: () => void;
    reject: (err: unknown) => void;
    cleanup: () => void;
  }> = [];

  constructor(maxConcurrent = MAX_CONCURRENT_PREVIEWS) {
    this.maxConcurrent = maxConcurrent;
  }

  private acquire(signal: AbortSignal): Promise<void> {
    if (signal.aborted) {
      return Promise.reject(new DOMException('Aborted', 'AbortError'));
    }
    if (this.active < this.maxConcurrent) {
      this.active += 1;
      return Promise.resolve();
    }
    return new Promise((resolve, reject) => {
      const onAbort = () => {
        const idx = this.waiters.findIndex(w => w.resolve === entry.resolve);
        if (idx >= 0) {
          this.waiters.splice(idx, 1);
        }
        reject(new DOMException('Aborted', 'AbortError'));
      };
      const entry = {
        resolve: () => {
          this.active += 1;
          resolve();
        },
        reject,
        cleanup: () => signal.removeEventListener('abort', onAbort),
      };
      signal.addEventListener('abort', onAbort, { once: true });
      this.waiters.push(entry);
    });
  }

  private release(): void {
    this.active = Math.max(0, this.active - 1);
    const next = this.waiters.shift();
    if (next) {
      next.cleanup();
      next.resolve();
    }
  }

  async enqueue<T>(signal: AbortSignal, fn: () => Promise<T>): Promise<T> {
    await this.acquire(signal);
    try {
      return await fn();
    } finally {
      this.release();
    }
  }
}
