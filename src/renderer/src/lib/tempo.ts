import { useEffect, useRef, useState } from 'react'
import { audioLevels } from './audio-levels'
import { step } from './diagnostics'
import { CONFIDENT, ONSET_HOP, OnsetDetector, estimateSpeed } from './tempo-math'

/**
 * How fast the music plays compared with the original song, heard from the audio itself: for
 * sped up and slowed uploads, so their lyrics can be stretched to match. The beat is measured
 * against the original's tempo (Deezer's figure) for a few tens of seconds, then the overlay
 * stops listening.
 */

/** The envelope kept for each estimate. */
const KEEP_S = 25
/** No estimate before this much has been heard. */
const MIN_S = 10
const ESTIMATE_EVERY_MS = 2000
/** Two estimates this close (0.5%) agree. */
const AGREE = 0.005
/** Done once this many estimates in a row agreed. */
const STABLE_COUNT = 3
/** Heard this long without a clear beat: give up (the speed stays unknown). */
const GIVE_UP_S = 45
/** Samples per audio callback: about 23 a second at 48 kHz, each a few microseconds of work. */
const BLOCK = 2048

export interface TempoMatch {
  /** Playback speed vs the original: measured tempo / originalBpm, searched in [0.6, 1.6]. >1 = sped up. null until confident. */
  ratio: number | null
  /** 0..1, how clearly the beat matched. */
  confidence: number
  /** Still listening. */
  measuring: boolean
}

const IDLE: TempoMatch = { ratio: null, confidence: 0, measuring: false }

/** One song's measurement: the envelope heard so far, and the answers. */
class Measurement {
  done = false
  private detector: OnsetDetector | null = null
  private envelope: number[] = []
  /** Envelope frames heard in all, for giving up. */
  private heard = 0
  private ratio: number | null = null
  private confidence = 0
  private agreed = 0
  private last: number | null = null
  private node: ScriptProcessorNode | null = null
  private mute: GainNode | null = null
  private source: AudioNode | null = null
  private readonly originalBpm: number

  constructor(originalBpm: number) {
    this.originalBpm = originalBpm
  }

  /** Listens to `tap` (the node the music goes through), or to nothing when it's null. */
  attach(tap: AnalyserNode | null): void {
    if (tap === this.source) return
    this.detach()
    if (!tap || this.done) return
    const context = tap.context
    if (!this.detector || this.detector.fps !== context.sampleRate / ONSET_HOP) {
      // Another sample rate: what was heard so far no longer lines up in time.
      this.detector = new OnsetDetector(context.sampleRate)
      this.envelope = []
    }
    const detector = this.detector
    // ScriptProcessorNode is deprecated but needs no separate module, which this page's
    // security policy would have to allow; the work per callback is tiny.
    const node = context.createScriptProcessor(BLOCK, 1, 1)
    node.channelCount = 1
    node.channelCountMode = 'explicit'
    node.channelInterpretation = 'speakers'
    const mute = context.createGain()
    mute.gain.value = 0
    node.onaudioprocess = (event) => {
      const before = this.envelope.length
      detector.process(event.inputBuffer.getChannelData(0), this.envelope)
      this.heard += this.envelope.length - before
      const keep = Math.ceil(KEEP_S * detector.fps)
      if (this.envelope.length > keep * 1.5) this.envelope.splice(0, this.envelope.length - keep)
    }
    // The processor only runs while connected through to the output; the muted gain adds nothing.
    tap.connect(node)
    node.connect(mute)
    mute.connect(context.destination)
    this.node = node
    this.mute = mute
    this.source = tap
  }

  detach(): void {
    if (this.node) {
      this.node.onaudioprocess = null
      try {
        this.source?.disconnect(this.node)
      } catch {
        // Already gone with its context.
      }
      this.node.disconnect()
      this.mute?.disconnect()
    }
    this.node = null
    this.mute = null
    this.source = null
  }

  /** A new estimate from what's been heard, or null when there's nothing new to say. */
  step(hintRatio: number | null): TempoMatch | null {
    const detector = this.detector
    if (this.done || !detector) return null
    if (this.ratio === null && this.heard >= GIVE_UP_S * detector.fps) {
      this.done = true
      this.detach()
      step('tempo', `no clear beat after ${GIVE_UP_S} s (last confidence ${this.confidence.toFixed(2)}), giving up`)
      return { ratio: null, confidence: this.confidence, measuring: false }
    }
    if (this.envelope.length < MIN_S * detector.fps) return null
    const keep = Math.ceil(KEEP_S * detector.fps)
    const recent = this.envelope.length > keep ? this.envelope.slice(-keep) : this.envelope
    const estimate = estimateSpeed(recent, detector.fps, this.originalBpm, hintRatio)
    if (!estimate) return null
    step('tempo', `heard ${Math.round(this.heard / detector.fps)} s: ×${estimate.ratio.toFixed(3)} of ${this.originalBpm} BPM, confidence ${estimate.confidence.toFixed(2)}${hintRatio ? `, hint ×${hintRatio.toFixed(2)}` : ''}`)
    this.confidence = estimate.confidence
    if (estimate.confidence < CONFIDENT) {
      this.last = null
      this.agreed = 0
      return { ratio: this.ratio, confidence: estimate.confidence, measuring: true }
    }
    const agrees = this.last !== null && Math.abs(estimate.ratio / this.last - 1) <= AGREE
    this.agreed = agrees ? this.agreed + 1 : 1
    this.last = estimate.ratio
    // Two in a row that agree: worth using. Three: settled, stop listening.
    if (this.agreed >= 2) this.ratio = estimate.ratio
    if (this.agreed >= STABLE_COUNT) {
      this.done = true
      this.detach()
      step('tempo', `settled on ×${estimate.ratio.toFixed(3)}`)
    }
    return { ratio: this.ratio, confidence: estimate.confidence, measuring: !this.done }
  }
}

/**
 * Listens while `active` (lyrics found, synced, song playing) for this `trackKey`, and compares
 * the music's beat with `originalBpm` (Deezer's tempo for the original song; null = don't measure).
 * Starts over on a new trackKey. Stops listening once the answer is stable (saves CPU).
 * `hintRatio`, optional: the speed the song lengths suggest, to choose between half and double
 * tempo when the beat fits both.
 */
export function useTempoMatch(options: { active: boolean; trackKey: string; originalBpm: number | null; hintRatio?: number | null }): TempoMatch {
  const { active, trackKey, originalBpm } = options
  const key = trackKey && originalBpm && originalBpm > 0 ? `${trackKey}|${originalBpm}` : ''
  const [state, setState] = useState<{ key: string; match: TempoMatch }>({ key: '', match: IDLE })
  const measurement = useRef<{ key: string; value: Measurement } | null>(null)
  const hint = useRef(options.hintRatio ?? null)
  hint.current = options.hintRatio ?? null

  useEffect(() => {
    if (!key || !originalBpm) return
    if (measurement.current?.key !== key) measurement.current = { key, value: new Measurement(originalBpm) }
    const current = measurement.current.value
    if (!active || current.done) return
    setState((previous) => (previous.key === key ? { key, match: { ...previous.match, measuring: true } } : { key, match: { ...IDLE, measuring: true } }))
    const release = audioLevels.requestCapture()
    const follow = () => current.attach(audioLevels.tap)
    follow()
    const stopFollowing = audioLevels.onTapChange(follow)
    const timer = window.setInterval(() => {
      const match = current.step(hint.current)
      if (match) setState({ key, match })
      if (current.done) {
        window.clearInterval(timer)
        stopFollowing()
        release()
      }
    }, ESTIMATE_EVERY_MS)
    return () => {
      window.clearInterval(timer)
      stopFollowing()
      current.detach()
      release()
      setState((previous) => (previous.key === key ? { key, match: { ...previous.match, measuring: false } } : previous))
    }
  }, [active, key, originalBpm])

  return state.key === key ? state.match : IDLE
}
