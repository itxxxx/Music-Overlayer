import { net } from 'electron'
import { namesMatch, normalizeForMatch } from './artwork-lookup'

/**
 * A song's tempo (BPM) and length from Deezer's public API (no key). The overlay compares the
 * tempo with the music's own beat to tell how much faster or slower an edit plays than the song.
 */

const API = 'https://api.deezer.com'
const TIMEOUT_MS = 6000
/** Deezer allows 50 requests every 5 s; this stays far below. */
const MIN_GAP_MS = 300
const CACHE_SIZE = 150

export interface SongTempo {
  /** null when Deezer doesn't know it (it says 0). */
  bpm: number | null
  durationS: number | null
}

interface DeezerTrack {
  id?: number
  title?: string
  title_short?: string
  duration?: number
  bpm?: number
  artist?: { name?: string }
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

export class DeezerTempo {
  private readonly cache = new Map<string, SongTempo | null>()
  private lastRequestAt = 0

  /** The song's tempo and length, or null when Deezer has no such song. Throws when unreachable. */
  async find(title: string, artist: string, durationS: number | null): Promise<SongTempo | null> {
    const key = `${normalizeForMatch(artist)}|${normalizeForMatch(title)}`
    if (this.cache.has(key)) return this.cache.get(key) ?? null

    const search = await this.get<{ data?: DeezerTrack[] }>('/search', { q: `artist:"${artist}" track:"${title}"`, limit: '10' })
    const found = (search?.data ?? []).filter(
      (track) => namesMatch(track.title_short || track.title || '', title) && namesMatch(track.artist?.name ?? '', artist)
    )
    // Several releases of the song: the one with the lyrics' length, else Deezer's first.
    if (durationS) found.sort((a, b) => Math.abs((a.duration ?? 0) - durationS) - Math.abs((b.duration ?? 0) - durationS))
    let tempo: SongTempo | null = null
    // The search leaves the tempo out: each candidate's own page has it (often 0 on some releases).
    for (const candidate of found.slice(0, 3)) {
      if (typeof candidate.id !== 'number') continue
      const track = await this.get<DeezerTrack>(`/track/${candidate.id}`, {})
      const bpm = typeof track?.bpm === 'number' && track.bpm > 30 && track.bpm < 300 ? track.bpm : null
      const length = typeof track?.duration === 'number' && track.duration > 0 ? track.duration : null
      tempo ??= { bpm, durationS: length }
      if (bpm) {
        tempo = { bpm, durationS: length }
        break
      }
    }
    this.cache.set(key, tempo)
    while (this.cache.size > CACHE_SIZE) this.cache.delete(this.cache.keys().next().value as string)
    return tempo
  }

  private async get<T>(path: string, params: Record<string, string>): Promise<T | null> {
    const wait = this.lastRequestAt + MIN_GAP_MS - Date.now()
    if (wait > 0) await delay(wait)
    this.lastRequestAt = Date.now()
    const query = new URLSearchParams(params).toString()
    const response = await net.fetch(`${API}${path}${query ? `?${query}` : ''}`, {
      signal: AbortSignal.timeout(TIMEOUT_MS),
      headers: { Accept: 'application/json' }
    })
    if (!response.ok) throw new Error(`Deezer answered ${response.status}`)
    const data = (await response.json()) as T & { error?: unknown }
    // Deezer answers errors (an unknown id, too many requests) with 200 and an "error" field.
    if (data && typeof data === 'object' && 'error' in data && data.error) return null
    return data
  }
}
