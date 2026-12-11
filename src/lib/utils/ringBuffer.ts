/**
 * Fixed-capacity Float64 ring buffer for O(1) push and zero-GC telemetry history.
 */
export class Float64RingBuffer {
  private readonly buf: Float64Array;
  private head = 0;
  private count = 0;

  readonly capacity: number;

  constructor(capacity: number) {
    this.capacity = capacity;
    this.buf = new Float64Array(capacity);
  }

  get length(): number {
    return this.count;
  }

  push(value: number): void {
    this.buf[this.head] = value;
    this.head += 1;
    if (this.head >= this.capacity) {
      this.head = 0;
    }
    if (this.count < this.capacity) {
      this.count += 1;
    }
  }

  /**
   * Read element at chronological index `i` (0 = oldest, length - 1 = newest).
   */
  at(i: number): number {
    if (i < 0 || i >= this.count) return 0;
    const start = this.count < this.capacity ? 0 : this.head;
    let idx = start + i;
    if (idx >= this.capacity) idx -= this.capacity;
    return this.buf[idx];
  }

  /**
   * Read element at chronological index `i` within the last `limit` samples.
   */
  atTail(limit: number, i: number): number {
    const n = Math.min(this.count, limit);
    if (i < 0 || i >= n) return 0;
    const offset = this.count - n + i;
    return this.at(offset);
  }

  /**
   * Effective number of samples available for a given window limit.
   */
  tailLength(limit: number): number {
    return Math.min(this.count, limit);
  }

  /**
   * Copy up to the last `limit` samples in chronological order into `out` (reusing the typed array).
   * Returns the number of samples written.
   */
  copyTailInto(limit: number, out: Float64Array): number {
    const n = Math.min(this.count, limit, out.length);
    if (n === 0) return 0;
    const start = this.count < this.capacity ? 0 : this.head;
    const skip = this.count - n;
    let idx = start + skip;
    if (idx >= this.capacity) idx -= this.capacity;

    const firstPart = Math.min(n, this.capacity - idx);
    out.set(this.buf.subarray(idx, idx + firstPart), 0);
    if (firstPart < n) {
      out.set(this.buf.subarray(0, n - firstPart), firstPart);
    }
    return n;
  }

  /**
   * Returns peak value within the last `limit` samples.
   */
  tailMax(limit: number): number {
    const n = Math.min(this.count, limit);
    if (n === 0) return 0;
    const start = this.count < this.capacity ? 0 : this.head;
    let idx = start + (this.count - n);
    if (idx >= this.capacity) idx -= this.capacity;
    let peak = 0;
    for (let i = 0; i < n; i++) {
      const v = this.buf[idx];
      if (v > peak) peak = v;
      idx += 1;
      if (idx >= this.capacity) idx = 0;
    }
    return peak;
  }
}
