import { net } from 'electron'
import type { LyricLine } from '../../shared/types'
import { normalizeForMatch } from './artwork-lookup'
import { clip, MAX_LINES, parseLrc, plainLines, type ProviderLyrics, type ProviderQuery } from './lyrics-format'

/**
 * Lyrics from LiriQo (https://github.com/AlFarrizi-Studio/LiriQo), a free hosted API that asks
 * several sources at once (Apple Music, KuGou, QQ Music, NetEase, LRCLIB...) and answers with all
 * it found. Its terms ask every request to name the app (User-Agent) and the installation
 * (X-Client-ID, not a secret), to keep the source's name with the lyrics, and to go easy: no
 * polling, back off on 429, cache what can be.
 */

const API = 'https://api.liriqo-alfarrizi.my.id/v1'
/** A song nobody asked for yet takes it a few seconds (3–6 s measured): it asks every source. */
const TIMEOUT_MS = 10_000
/** At most one request this often, however fast tracks change. */
const MIN_GAP_MS = 1000
/** A 429 is waited out once if it asks for this long at most; otherwise the lookup fails. */
const MAX_RETRY_AFTER_MS = 5000
const CACHE_SIZE = 100

/** Source ids LiriQo sends -> the name to credit. Unknown ones fall back to `upstreamProvider`. */
const PROVIDER_NAMES: Record<string, string> = {
  apple_music_liriqo: 'Apple Music',
  unison_community: 'Unison',
  netease: 'NetEase Cloud Music',
  petitlyrics: 'PetitLyrics',
  kugou_legato: 'KuGou',
  kuwo: 'Kuwo',
  migu: 'Migu Music',
  qq_portato: 'QQ Music',
  lrclib: 'LRCLIB',
  ytm_line: 'YouTube Music'
}

/**
 * Credit lines some sources (KuGou, QQ Music, NetEase) put before the words: "Lyrics by：...",
 * "作词 : ...". Not sung, so not shown.
 */
const CREDIT_LINE =
  /^\s*(?:lyrics|lyricist|words|written|composed|composer|music|produced|producer|arranged|arranger|mixed|mastered|vocals?|作词|作詞|作曲|编曲|編曲|制作人|製作人|词|曲)(?:\s*by)?\s*[:：]/i

interface LiriqoTimed {
  text?: string
  start?: number
  isBackground?: boolean
  isInstrumental?: boolean
}

interface LiriqoTrack {
  provider?: string
  upstreamProvider?: string
  lyricsSource?: string
  syncLevel?: string
  title?: string
  artist?: string
  duration?: number
  plain?: string | null
  timed?: LiriqoTimed[] | null
  lrc?: string | null
}

interface LiriqoAnswer {
  error?: string
  count?: number
  metadata?: { title?: string; artist?: string; duration?: number } | null
  primary?: LiriqoTrack | null
  tracks?: LiriqoTrack[] | null
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

/** The track's synced lines: the main voice only (Apple's background vocals overlap it). */
function timedLines(track: LiriqoTrack): LyricLine[] {
  if (Array.isArray(track.timed) && track.timed.length > 0) {
    const lines: LyricLine[] = []
    for (const entry of track.timed) {
      if (!entry || entry.isBackground || typeof entry.start !== 'number' || !Number.isFinite(entry.start)) continue
      const words = typeof entry.text === 'string' ? entry.text.replace(/\s+/g, ' ').trim() : ''
      // Only the first lines can be credits: a line in the middle saying "Music:" is sung.
      if (lines.filter((line) => line.text).length < 4 && CREDIT_LINE.test(words)) continue
      const text = entry.isInstrumental ? '' : words
      // An empty line is a pause (an instrumental break); two in a row say nothing more.
      if (!text && (lines.length === 0 || !lines[lines.length - 1].text)) continue
      lines.push({ timeMs: Math.max(0, Math.round(entry.start)), text: clip(text) })
    }
    return lines.sort((a, b) => a.timeMs - b.timeMs).slice(0, MAX_LINES)
  }
  return typeof track.lrc === 'string' && track.lrc.trim() ? parseLrc(track.lrc) : []
}

function plainOf(track: LiriqoTrack): LyricLine[] {
  if (typeof track.plain !== 'string' || !track.plain.trim()) return []
  const lines = plainLines(track.plain)
  // Same credit lines as in the synced ones, at the top.
  while (lines.length > 0 && (CREDIT_LINE.test(lines[0].text) || !lines[0].text)) lines.shift()
  return lines
}

function providerName(track: LiriqoTrack): string {
  const id = track.provider ?? ''
  return PROVIDER_NAMES[id] ?? track.upstreamProvider ?? track.lyricsSource ?? (id || 'LiriQo')
}

export class LiriqoLyrics {
  private readonly cache = new Map<string, ProviderLyrics | null>()
  private readonly pending = new Map<string, Promise<ProviderLyrics | null>>()
  private lastRequestAt = 0
  private readonly userAgent: string
  private readonly clientId: string

  /** clientId: a stable random id for this installation (their X-Client-ID). */
  constructor(userAgent: string, clientId: string) {
    this.userAgent = userAgent
    this.clientId = clientId
  }

  /** null when LiriQo has nothing for it; throws on network/server errors. */
  find(query: ProviderQuery): Promise<ProviderLyrics | null> {
    const title = query.title.trim()
    const artist = query.artist.trim()
    if (!title) return Promise.resolve(null)
    const key = `${normalizeForMatch(title)}|${normalizeForMatch(artist)}|${query.seconds || 0}`
    if (this.cache.has(key)) {
      const hit = this.cache.get(key) ?? null
      // Keep recently used entries at the end, so the oldest are dropped first.
      this.cache.delete(key)
      this.cache.set(key, hit)
      return Promise.resolve(hit)
    }
    const running = this.pending.get(key)
    if (running) return running
    const lookup = this.lookUp({ ...query, title, artist })
      .then((result) => {
        this.cache.set(key, result)
        while (this.cache.size > CACHE_SIZE) this.cache.delete(this.cache.keys().next().value as string)
        return result
      })
      .finally(() => this.pending.delete(key))
    this.pending.set(key, lookup)
    return lookup
  }

  private async lookUp(query: ProviderQuery): Promise<ProviderLyrics | null> {
    const params: Record<string, string> = { title: query.title }
    if (query.artist) params.artist = query.artist
    if (query.album) params.album = query.album
    if (query.seconds > 0) params.duration = String(Math.round(query.seconds))
    const answer = await this.request(params)
    if (!answer || answer.error || !Array.isArray(answer.tracks) || answer.tracks.length === 0) return null
    return this.best(answer)
  }

  /** Synced before plain; among the synced, the one LiriQo ranks first (`primary`), then in order. */
  private best(answer: LiriqoAnswer): ProviderLyrics | null {
    const tracks = (answer.tracks ?? []).filter((track): track is LiriqoTrack => Boolean(track))
    const primary = answer.primary?.provider
    const ordered = [...tracks].sort((a, b) => (a.provider === primary ? 0 : 1) - (b.provider === primary ? 0 : 1))
    const result = (track: LiriqoTrack, synced: boolean, lines: LyricLine[]): ProviderLyrics => ({
      instrumental: false,
      synced,
      lines,
      title: track.title ?? answer.metadata?.title ?? '',
      artist: track.artist ?? answer.metadata?.artist ?? '',
      durationS: typeof track.duration === 'number' && track.duration > 0 ? track.duration : (answer.metadata?.duration ?? null),
      credit: { source: 'LiriQo', sourceUrl: 'https://github.com/AlFarrizi-Studio/LiriQo', by: providerName(track) }
    })

    for (const track of ordered) {
      if (track.syncLevel === 'plain') continue
      const lines = timedLines(track)
      if (lines.some((line) => line.text)) return result(track, true, lines)
    }
    for (const track of ordered) {
      const lines = plainOf(track)
      if (lines.some((line) => line.text)) return result(track, false, lines)
    }
    return null
  }

  /** null on "not found" (404); throws on anything else that went wrong. Waits out one short 429. */
  private async request(params: Record<string, string>, retried = false): Promise<LiriqoAnswer | null> {
    const wait = this.lastRequestAt + MIN_GAP_MS - Date.now()
    if (wait > 0) await delay(wait)
    this.lastRequestAt = Date.now()
    const url = `${API}/lyrics?${new URLSearchParams(params).toString()}`
    const response = await net.fetch(url, {
      signal: AbortSignal.timeout(TIMEOUT_MS),
      headers: { Accept: 'application/json', 'User-Agent': this.userAgent, 'X-Client-ID': this.clientId }
    })
    if (response.status === 404) return null
    if (response.status === 429) {
      const seconds = Number(response.headers.get('retry-after'))
      const ms = Number.isFinite(seconds) && seconds > 0 ? seconds * 1000 : MIN_GAP_MS * 2
      if (retried || ms > MAX_RETRY_AFTER_MS) throw new Error('LiriQo is busy (429)')
      await delay(ms)
      return this.request(params, true)
    }
    if (!response.ok) throw new Error(`LiriQo answered ${response.status}`)
    return (await response.json()) as LiriqoAnswer
  }
}
