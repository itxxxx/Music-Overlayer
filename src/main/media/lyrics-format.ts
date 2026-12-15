import type { LyricLine, LyricsCredit } from '../../shared/types'

/**
 * What every lyrics source (LRCLIB, Unison, LiriQo) turns its answer into, and the helpers to
 * read the formats they send.
 */

export const MAX_LINES = 600
export const MAX_LINE_LENGTH = 300

/** A song to look up. `seconds`: its length, 0 when unknown or not to be used (an edit). */
export interface ProviderQuery {
  title: string
  artist: string
  album: string
  seconds: number
}

/** One source's lyrics for a song. */
export interface ProviderLyrics {
  instrumental: boolean
  synced: boolean
  lines: LyricLine[]
  /** The song the lyrics are for, as the source names it, and its length if known (seconds). */
  title: string
  artist: string
  durationS: number | null
  /** Who to credit (the source, and the person who submitted them where it says). */
  credit: LyricsCredit
}

export function clip(text: string): string {
  return text.length > MAX_LINE_LENGTH ? `${text.slice(0, MAX_LINE_LENGTH - 1)}…` : text
}

/**
 * LRC: "[mm:ss.xx] words", sometimes several times on one line ("[00:12.00][01:30.00] chorus"),
 * an "[offset:+250]" tag, and word timings ("<00:12.50>") that only karaoke players use.
 */
export function parseLrc(lrc: string): LyricLine[] {
  const lines: LyricLine[] = []
  let offset = 0
  const stamp = /\[(\d{1,3}):(\d{1,2}(?:[.:]\d{1,3})?)\]/g
  for (const raw of lrc.split(/\r?\n/)) {
    const offsetTag = /^\[offset:\s*([+-]?\d+)\s*\]/i.exec(raw.trim())
    if (offsetTag) {
      offset = Number(offsetTag[1]) || 0
      continue
    }
    const times: number[] = []
    stamp.lastIndex = 0
    let match: RegExpExecArray | null
    let end = 0
    while ((match = stamp.exec(raw)) && match.index === end) {
      const seconds = Number(match[2].replace(':', '.'))
      times.push(Math.round((Number(match[1]) * 60 + seconds) * 1000))
      end = stamp.lastIndex
    }
    if (times.length === 0) continue
    const rest = raw.slice(end).replace(/<\d{1,3}:\d{1,2}(?:[.:]\d{1,3})?>/g, '').replace(/\s+/g, ' ').trim()
    for (const time of times) lines.push({ timeMs: time, text: clip(rest) })
  }
  // A positive offset means the lyrics come sooner.
  return lines
    .map((line) => ({ ...line, timeMs: Math.max(0, line.timeMs - offset) }))
    .sort((a, b) => a.timeMs - b.timeMs)
    .slice(0, MAX_LINES)
}

export function plainLines(text: string): LyricLine[] {
  return text
    .split(/\r?\n/)
    .map((line) => ({ timeMs: 0, text: clip(line.trim()) }))
    .slice(0, MAX_LINES)
}

