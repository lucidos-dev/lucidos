export const TOO_FEW_BELOW = 5;

export function summarize(values) {
  const sorted = values.filter(Number.isFinite).sort((a, b) => a - b);
  const n = sorted.length;
  if (n < TOO_FEW_BELOW) return { n, tooFew: true };
  return { n, p50: percentile(sorted, 0.5), p90: percentile(sorted, 0.9) };
}

function percentile(sorted, q) {
  const rank = q * (sorted.length - 1);
  const lo = Math.floor(rank);
  const hi = Math.ceil(rank);
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (rank - lo);
}

export function countBy(values) {
  const counts = {};
  for (const v of values) counts[v] = (counts[v] || 0) + 1;
  return counts;
}
