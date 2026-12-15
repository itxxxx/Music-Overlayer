import { useCallback, useEffect, useRef, useState } from 'react'
import type { LyricLine, LyricsResult, MediaSession } from '../../../shared/types'

/** Show a line this much before its time: it takes a moment to fade in, and the player reports late. */
const LEAD_MS = 220
/** Look again at least this often (a seek, a player that drifts). */
const RECHECK_MS = 1000
/** A lookup that failed (offline, say) is tried again after this long. */
const RETRY_MS = 60_000

export interface LyricsState {
  /** "off": the lyrics are turned off or nothing plays. */
  status: 'off' | 'loading' | LyricsResult['status']
  synced: boolean
  lines: LyricLine[]
  /** The closest match's song and artist, when no song matched for sure. */
  guess?: LyricsResult['guess']
  credit?: LyricsResult['credit']
  song?: LyricsResult['song']
  speedEdit?: boolean
}

const OFF: LyricsState = { status: 'off', synced: false, lines: [] }
const LOADING: LyricsState = { status: 'loading', synced: false, lines: [] }

/** A speed that can be the same song played faster or slower (an edit), not another song. */
function plausibleSpeed(speed: number): boolean {
  return Number.isFinite(speed) && speed >= 0.6 && speed <= 1.6
}
/** Below this far from 1, a measured tempo is the song at its own speed (measuring isn't exact). */
const SAME_SPEED = 0.03
/** Lengths this close (2%) are the same version, played at its own speed. */
const SAME_LENGTH = 0.02
/** The tempo and the lengths agree when this close: the lengths are then the more exact figure. */
const AGREE = 0.04

export interface LyricsSpeed {
  /** How much faster (>1) or slower the music plays than the lyrics' times say. */
  speed: number
  /** What decided it, for the log. */
  why: string
}

/**
 * How much faster (>1) or slower the music plays than the lyrics' times say: lyric time = song
 * position × speed. In order of how much each can be trusted:
 * - a title that says it's an edit ("sped up", "slowed"): the lyrics' length over the track's;
 * - the same length and no such words: the song at its own speed (a beat measured wrong, or a
 *   tempo Deezer has wrong, can't stretch a normal song);
 * - otherwise (no usable length: a player that reports a wrong one, say) the beat
 *   (`tempoSpeed`: the music's tempo over the original song's), when it was measured clearly.
 */
/** The lyrics' version's length over the track's, when both are known and could be one song. */
function lengthRatio(lyrics: LyricsState, trackDurationMs: number): { lyricsS: number | null; trackS: number | null; byLength: number | null } {
  // The lyrics' version's length; for lyrics that didn't say, the original's (Deezer's).
  const lyricsS = lyrics.song?.durationS ?? lyrics.song?.bpmDurationS ?? null
  const trackS = trackDurationMs > 0 ? trackDurationMs / 1000 : null
  const byLength = lyricsS && trackS && plausibleSpeed(lyricsS / trackS) ? lyricsS / trackS : null
  return { lyricsS, trackS, byLength }
}

export function lyricsSpeed(lyrics: LyricsState, trackDurationMs: number, tempoSpeed: number | null): LyricsSpeed {
  if (!lyrics.synced) return { speed: 1, why: 'not synced' }
  const song = lyrics.song
  const { lyricsS, trackS, byLength } = lengthRatio(lyrics, trackDurationMs)
  const lengths = byLength ? `lyrics ${Math.round(lyricsS ?? 0)} s, track ${Math.round(trackS ?? 0)} s` : `lengths unusable (lyrics ${lyricsS ? Math.round(lyricsS) : '?'} s, track ${trackS ? Math.round(trackS) : '?'} s)`
  // The tempo compares the music with the original release; the lyrics may be for another
  // version of it (already slowed, say): their own speed against the original comes off.
  const originalS = song?.bpmDurationS ?? null
  const lyricsVsOriginal = originalS && song?.durationS && plausibleSpeed(originalS / song.durationS) ? originalS / song.durationS : 1
  const byTempo = tempoSpeed !== null && plausibleSpeed(tempoSpeed) ? tempoSpeed / lyricsVsOriginal : null
  const beat = byTempo ? `beat ×${byTempo.toFixed(3)}` : song?.bpm ? 'beat not measured (yet)' : 'no tempo for this song'

  if (byLength && Math.abs(byLength - 1) > SAME_LENGTH) {
    // (The beat, when measured, is only logged here: lengths are the surer figure.)
    if (lyrics.speedEdit) return { speed: byLength, why: `edit by its title, ${lengths} (${beat})` }
    // Another length with no word of an edit: a sped up upload that doesn't say so, or simply
    // another version (radio edit, longer intro). Only the beat agreeing tells them apart.
    if (byTempo && Math.abs(byLength / byTempo - 1) < AGREE) return { speed: byLength, why: `${lengths}, and the ${beat} agrees` }
    return { speed: 1, why: `${lengths} differ but nothing says it's an edit (${beat})` }
  }
  if (byLength && !lyrics.speedEdit) return { speed: 1, why: `same length (${lengths})` }
  if (byTempo && Math.abs(byTempo - 1) >= SAME_SPEED) return { speed: byTempo, why: `${beat} (${lengths})` }
  return { speed: 1, why: `${beat}, ${lengths}` }
}

/**
 * Which way to lean when the beat fits both a speed and half or double it (1.5× or 0.75×): the
 * lengths when they're believable, else what the title says ("sped up" faster, "slowed" slower).
 */
export function tempoHint(lyrics: LyricsState, trackDurationMs: number, title: string): number | undefined {
  const originalS = lyrics.song?.bpmDurationS ?? lyrics.song?.durationS ?? null
  const trackS = trackDurationMs > 0 ? trackDurationMs / 1000 : null
  if (originalS && trackS && plausibleSpeed(originalS / trackS)) return originalS / trackS
  if (/\b(sped\s*up|speed\s*up|spedup|nightcore)\b/i.test(title)) return 1.25
  if (/\b(slowed|daycore)\b/i.test(title)) return 0.8
  return undefined
}

/** Where each song's sync nudge is kept (this window's storage survives restarts). */
const OFFSETS_KEY = 'music-overlayer:lyrics-offsets'
const MAX_OFFSETS = 300
/** The most the lyrics can be moved, either way. */
export const MAX_LYRICS_OFFSET_MS = 30_000

function readOffsets(): Record<string, number> {
  try {
    const value: unknown = JSON.parse(window.localStorage.getItem(OFFSETS_KEY) ?? '{}')
    return value && typeof value === 'object' ? (value as Record<string, number>) : {}
  } catch {
    return {}
  }
}

/**
 * How far the user moved a song's lyrics (ms, positive: they come sooner), for the lyrics of
 * another version (an edit, a longer intro) that run early or late. Remembered per song.
 */
export function useLyricsOffset(trackKey: string): [number, (offsetMs: number) => void] {
  const [offsets, setOffsets] = useState(readOffsets)
  const offset = trackKey ? (offsets[trackKey] ?? 0) : 0
  const setOffset = useCallback(
    (value: number) => {
      if (!trackKey) return
      const clamped = Math.round(Math.min(MAX_LYRICS_OFFSET_MS, Math.max(-MAX_LYRICS_OFFSET_MS, value)))
      setOffsets((previous) => {
        const next = { ...previous }
        delete next[trackKey]
        if (clamped !== 0) next[trackKey] = clamped
        const keys = Object.keys(next)
        for (const key of keys.slice(0, Math.max(0, keys.length - MAX_OFFSETS))) delete next[key]
        try {
          window.localStorage.setItem(OFFSETS_KEY, JSON.stringify(next))
        } catch {
          // Full or unavailable: the nudge lasts until the overlay restarts.
        }
        return next
      })
    },
    [trackKey]
  )
  return [offset, setOffset]
}

/** Answers per track, so going back to a song doesn't ask again. */
const answers = new Map<string, { result: LyricsResult; at: number }>()

/** The shown track's lyrics, looked up once per track while `enabled`. */
export function useLyrics(session: MediaSession | null, enabled: boolean): LyricsState {
  const trackKey = session?.trackKey ?? ''
  const title = session?.title ?? ''
  const [state, setState] = useState<{ key: string; lyrics: LyricsState }>({ key: '', lyrics: OFF })

  // The query is taken from the session when the track changes; later updates of the same track
  // (a duration that shows up late) don't ask again.
  const query = session ? { title: session.title, artist: session.artist, album: session.album, durationMs: session.durationMs } : null
  const queryRef = useRef(query)
  queryRef.current = query

  useEffect(() => {
    if (!enabled || !trackKey || !title) return
    const key = trackKey
    const known = answers.get(key)
    if (known && (known.result.status !== 'error' || Date.now() - known.at < RETRY_MS)) {
      setState({ key, lyrics: known.result })
      return
    }
    let cancelled = false
    setState({ key, lyrics: LOADING })
    // A moment's wait: skipping through songs doesn't ask for every one of them.
    const timer = window.setTimeout(() => {
      const current = queryRef.current
      if (!current) return
      window.musicWidget.lyrics
        .find(current)
        .then((result) => {
          answers.set(key, { result, at: Date.now() })
          if (answers.size > 60) answers.delete(answers.keys().next().value as string)
          if (!cancelled) setState({ key, lyrics: result })
        })
        .catch(() => {
          if (!cancelled) setState({ key, lyrics: { status: 'error', synced: false, lines: [] } })
        })
    }, 350)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [enabled, trackKey, title, queryRef])

  if (!enabled || !trackKey || !title) return OFF
  return state.key === trackKey ? state.lyrics : LOADING
}

/** The last line that has started by `positionMs`, or -1 before the first. */
export function lineAt(lines: LyricLine[], positionMs: number): number {
  let low = 0
  let high = lines.length - 1
  let found = -1
  while (low <= high) {
    const middle = (low + high) >> 1
    if (lines[middle].timeMs <= positionMs) {
      found = middle
      low = middle + 1
    } else {
      high = middle - 1
    }
  }
  return found
}

/**
 * Which synced line is being sung. Wakes up right when the next line is due (not on a fixed
 * tick), and only while `active` (playing and shown).
 */
export function useCurrentLine(lyrics: LyricsState, getPosition: (now: number) => number, active: boolean, rate = 1): number {
  const [index, setIndex] = useState(-1)
  const { lines, synced } = lyrics
  useEffect(() => {
    if (!synced || lines.length === 0) {
      setIndex(-1)
      return
    }
    let timer = 0
    const check = () => {
      const position = getPosition(Date.now()) + LEAD_MS
      const current = lineAt(lines, position)
      setIndex(current)
      if (!active) return
      const next = lines[current + 1]
      const wait = next ? (next.timeMs - position) / Math.max(0.25, rate || 1) : RECHECK_MS
      timer = window.setTimeout(check, Math.min(RECHECK_MS, Math.max(30, wait + 5)))
    }
    check()
    return () => window.clearTimeout(timer)
  }, [lines, synced, getPosition, active, rate])
  return synced ? index : -1
}
