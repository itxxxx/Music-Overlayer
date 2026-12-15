/**
 * The arithmetic behind matching a sped up or slowed upload to the original song's tempo: an
 * onset envelope from raw audio (how much new sound starts at each moment), then the speed at
 * which the original's beat lines up best with that envelope's repetitions. No DOM or Web Audio
 * here, so it runs (and is tested) anywhere.
 */

/** Samples per envelope frame: about 187 frames a second at 48 kHz. */
export const ONSET_HOP = 256
/** The speeds searched: slowed down to 0.6×, sped up to 1.6×. */
export const MIN_RATIO = 0.6
export const MAX_RATIO = 1.6
/** How many beats' worth of repetition count towards a speed's score. */
const BEATS = 8
/** Below this the beat didn't stand out clearly enough to trust (see `confidenceOf`). */
export const CONFIDENT = 0.5

/** One-pole low-pass coefficient for a cut-off frequency. */
function onePole(cutoffHz: number, sampleRate: number): number {
  return 1 - Math.exp((-2 * Math.PI * cutoffHz) / sampleRate)
}

/**
 * Turns audio into an onset envelope, one value per ONSET_HOP samples: the rise in loudness of
 * the lows (kick, bass), mids and highs (snare, hats), each on a log scale and only counted
 * when it goes up, summed. Feed it blocks of any size; it keeps its place between them.
 */
export class OnsetDetector {
  readonly fps: number
  private readonly aLow: number
  private readonly aMid: number
  private readonly aHigh: number
  private low = 0
  private midLow = 0
  private highLow = 0
  private eLow = 0
  private eMid = 0
  private eHigh = 0
  private count = 0
  private last = [0, 0, 0]
  private primed = false

  constructor(sampleRate: number) {
    this.fps = sampleRate / ONSET_HOP
    this.aLow = onePole(180, sampleRate)
    this.aMid = onePole(220, sampleRate)
    this.aHigh = onePole(2200, sampleRate)
  }

  /** Adds this block's envelope values to `out`. */
  process(samples: Float32Array, out: number[]): void {
    const { aLow, aMid, aHigh } = this
    for (let i = 0; i < samples.length; i++) {
      const x = samples[i]
      this.low += aLow * (x - this.low)
      this.midLow += aMid * (x - this.midLow)
      this.highLow += aHigh * (x - this.highLow)
      const mid = this.highLow - this.midLow
      const high = x - this.highLow
      this.eLow += this.low * this.low
      this.eMid += mid * mid
      this.eHigh += high * high
      if (++this.count < ONSET_HOP) continue
      const levels = [Math.log(1e-7 + this.eLow), Math.log(1e-7 + this.eMid), Math.log(1e-7 + this.eHigh)]
      let rise = 0
      if (this.primed) for (let b = 0; b < 3; b++) rise += Math.max(0, levels[b] - this.last[b])
      this.last = levels
      this.primed = true
      out.push(rise)
      this.count = 0
      this.eLow = 0
      this.eMid = 0
      this.eHigh = 0
    }
  }
}

/**
 * The envelope with its slow swells taken out (a moving average over about half a second
 * subtracted, what's left below zero dropped), then centred on zero: only the sharp starts of
 * sounds remain, which is what repeats with the beat.
 */
function sharpen(envelope: ArrayLike<number>, fps: number): Float64Array {
  const n = envelope.length
  const half = Math.max(1, Math.round(fps * 0.25))
  const prefix = new Float64Array(n + 1)
  for (let i = 0; i < n; i++) prefix[i + 1] = prefix[i] + envelope[i]
  const out = new Float64Array(n)
  let sum = 0
  for (let i = 0; i < n; i++) {
    const from = Math.max(0, i - half)
    const to = Math.min(n, i + half + 1)
    const local = (prefix[to] - prefix[from]) / (to - from)
    out[i] = Math.max(0, envelope[i] - local)
    sum += out[i]
  }
  const mean = sum / n
  for (let i = 0; i < n; i++) out[i] -= mean
  return out
}

/** Autocorrelation up to `maxLag`, divided by the value at lag 0 (so 1 there, ±1 at most). */
function autocorrelation(x: Float64Array, maxLag: number): Float64Array {
  const n = x.length
  const acf = new Float64Array(maxLag + 1)
  for (let lag = 0; lag <= maxLag; lag++) {
    let sum = 0
    for (let i = 0; i + lag < n; i++) sum += x[i] * x[i + lag]
    acf[lag] = sum / (n - lag)
  }
  const zero = acf[0] || 1
  for (let lag = 0; lag <= maxLag; lag++) acf[lag] /= zero
  return acf
}

function at(acf: Float64Array, lag: number): number {
  const i = Math.floor(lag)
  if (i < 0 || i + 1 >= acf.length) return 0
  const t = lag - i
  return acf[i] * (1 - t) + acf[i + 1] * t
}

/** How well a beat every `lag` frames matches: the average over its first BEATS repeats. */
function beatScore(acf: Float64Array, lag: number): number {
  let sum = 0
  let used = 0
  for (let k = 1; k <= BEATS; k++) {
    const position = k * lag
    if (position + 1 >= acf.length) break
    sum += at(acf, position)
    used++
  }
  return used >= 2 ? sum / used : 0
}

export interface SpeedEstimate {
  /** Playback speed against the original (measured tempo / original tempo). >1 is sped up. */
  ratio: number
  /** 0–1: how far the best speed's beat stands out from the rest (CONFIDENT and up is usable). */
  confidence: number
}

/**
 * The playback speed at which the original's tempo (`originalBpm`) lines up best with the
 * envelope's repetitions, searched from MIN_RATIO to MAX_RATIO. Half and double tempo line up
 * too (every other beat is still a beat): when both are in range and score alike, the one
 * nearest `hintRatio` (the speed the lengths suggest) wins, else the one nearest 1×.
 */
export function estimateSpeed(envelope: ArrayLike<number>, fps: number, originalBpm: number, hintRatio: number | null = null): SpeedEstimate | null {
  if (!(originalBpm > 0) || envelope.length < fps * 6) return null
  const x = sharpen(envelope, fps)
  const lagOf = (ratio: number): number => ((60 / (originalBpm * ratio)) * fps)
  const maxLag = Math.min(Math.floor(x.length * 0.6), Math.ceil(lagOf(MIN_RATIO) * BEATS) + 2)
  if (maxLag < lagOf(MIN_RATIO) * 2) return null
  const acf = autocorrelation(x, maxLag)

  // Coarse search, then a finer one around the best few.
  const scores: number[] = []
  const ratios: number[] = []
  for (let ratio = MIN_RATIO; ratio <= MAX_RATIO + 1e-9; ratio += 0.002) {
    ratios.push(ratio)
    scores.push(beatScore(acf, lagOf(ratio)))
  }
  const sorted = [...scores].sort((a, b) => a - b)
  const median = sorted[Math.floor(sorted.length / 2)]
  const refine = (center: number): { ratio: number; score: number } => {
    let best = { ratio: center, score: beatScore(acf, lagOf(center)) }
    for (let ratio = center - 0.003; ratio <= center + 0.003; ratio += 0.0002) {
      if (ratio < MIN_RATIO || ratio > MAX_RATIO) continue
      const score = beatScore(acf, lagOf(ratio))
      if (score > best.score) best = { ratio, score }
    }
    return best
  }
  let topIndex = 0
  for (let i = 1; i < scores.length; i++) if (scores[i] > scores[topIndex]) topIndex = i
  let best = refine(ratios[topIndex])

  // Half or double the speed: pick between them as described above.
  const prefer = hintRatio && hintRatio >= MIN_RATIO && hintRatio <= MAX_RATIO ? hintRatio : 1
  for (const factor of [0.5, 2]) {
    const other = best.ratio * factor
    if (other < MIN_RATIO || other > MAX_RATIO) continue
    const candidate = refine(other)
    const alike = candidate.score >= best.score * 0.85
    if (alike && Math.abs(Math.log(candidate.ratio / prefer)) < Math.abs(Math.log(best.ratio / prefer))) best = candidate
  }
  return { ratio: best.ratio, confidence: confidenceOf(best.score, median) }
}

/**
 * A beat that's really there makes the envelope repeat strongly at its lag and much less
 * elsewhere; noise repeats about as weakly everywhere.
 */
function confidenceOf(best: number, median: number): number {
  return Math.max(0, Math.min(1, (best - median) / 0.12))
}
