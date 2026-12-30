export interface Jump { from: number; to: number }

/** Which lane beside the steps each jump runs in: the shortest run nearest, and none over another in the same lane. */
export function wayLanes(jumps: readonly Jump[]): number[] {
  const spans = jumps.map(({ from, to }, index) => ({ index, top: Math.min(from, to), bottom: Math.max(from, to) }));
  const lanes: { top: number; bottom: number }[][] = [];
  const placed = jumps.map(() => 0);
  for (const span of [...spans].sort((a, b) => a.bottom - a.top - (b.bottom - b.top) || a.top - b.top)) {
    let lane = lanes.findIndex((taken) => taken.every((other) => span.bottom < other.top || span.top > other.bottom));
    if (lane === -1) lane = lanes.push([]) - 1;
    lanes[lane]!.push(span);
    placed[span.index] = lane;
  }
  return placed;
}
