import { app, net } from 'electron'
import type { LyricsCredit, LyricsQuery, LyricsResult, LyricsSong } from '../../shared/types'
import { log } from '../log'
import { namesMatch, normalizeForMatch } from './artwork-lookup'
import { LiriqoLyrics } from './liriqo-lyrics'
import { parseLrc, plainLines, type ProviderLyrics, type ProviderQuery } from './lyrics-format'
import { DeezerTempo } from './deezer-tempo'
import { UnisonLyrics } from './unison-lyrics'

/**
 * Finds a song's lyrics. Asked only while "Lyrics" is on. LRCLIB (https://lrclib.net), a free,
 * open database, comes first; when it has nothing for the song, or only plain text, Unison
 * (community-synced lyrics, https://unison.betterlyrics.org) and then LiriQo (many sources) are
 * asked too. Synced lyrics (a time per line) are preferred; plain text is the fallback.
 */

const API = 'https://lrclib.net/api'
const TIMEOUT_MS = 8000
/** At most one request this often, however fast tracks change. */
const MIN_GAP_MS = 600
const CACHE_SIZE = 120
/** LRCLIB's own matching allows a couple of seconds; a search result may be a bit further off. */
const DURATION_SLACK_S = 4

interface LrclibRecord {
  id?: number
  trackName?: string
  artistName?: string
  albumName?: string
  duration?: number
  instrumental?: boolean
  plainLyrics?: string | null
  syncedLyrics?: string | null
}

const NONE: LyricsResult = { status: 'none', synced: false, lines: [] }
const LRCLIB_CREDIT: LyricsCredit = { source: 'LRCLIB', sourceUrl: 'https://lrclib.net' }

/**
 * Apple's public iTunes Search (also used for missing covers) lists songs by popularity: when
 * several artists have a song of the same name, it says which one is most likely meant.
 */
const ITUNES_URL = 'https://itunes.apple.com/search'
const ITUNES_GAP_MS = 2500

interface ItunesSong {
  trackName?: string
  artistName?: string
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

/** What a record holds: synced lines if any, else plain ones. */
function resultOf(record: LrclibRecord): LyricsResult {
  const song: LyricsSong = {
    title: record.trackName ?? '',
    artist: record.artistName ?? '',
    durationS: typeof record.duration === 'number' && record.duration > 0 ? record.duration : null,
    bpm: null
  }
  if (record.instrumental) return { status: 'instrumental', synced: false, lines: [], credit: LRCLIB_CREDIT, song }
  if (typeof record.syncedLyrics === 'string' && record.syncedLyrics.trim()) {
    const lines = parseLrc(record.syncedLyrics)
    if (lines.some((line) => line.text)) return { status: 'found', synced: true, lines, credit: LRCLIB_CREDIT, song }
  }
  if (typeof record.plainLyrics === 'string' && record.plainLyrics.trim()) {
    return { status: 'found', synced: false, lines: plainLines(record.plainLyrics), credit: LRCLIB_CREDIT, song }
  }
  return NONE
}

/** Another source's lyrics as a result. */
function providerResult(lyrics: ProviderLyrics, wanted: ProviderQuery): LyricsResult {
  const song: LyricsSong = {
    title: lyrics.title || wanted.title,
    artist: lyrics.artist || wanted.artist,
    durationS: lyrics.durationS && lyrics.durationS > 0 ? lyrics.durationS : null,
    bpm: null
  }
  if (lyrics.instrumental) return { status: 'instrumental', synced: false, lines: [], credit: lyrics.credit, song }
  if (lyrics.lines.length === 0 || !lyrics.lines.some((line) => line.text)) return NONE
  return { status: 'found', synced: lyrics.synced, lines: lyrics.lines, credit: lyrics.credit, song }
}

/** "Artist - Topic" (YouTube's auto channels), "VEVO", "(Official Video)"... gone. */
function cleanArtist(artist: string): string {
  return artist.replace(/\s+-\s+Topic$/i, '').replace(/VEVO$/i, '').trim()
}

/**
 * Edits re-uploaded on SoundCloud and YouTube ("song name sped up bass boost"): the same words
 * as the song, faster, slower or with effects. Removed from the name before looking it up.
 */
const EDIT_WORDS =
  'sped\\s*up|speed\\s*up|spedup|slowed(?:\\s*down)?|(?:\\+|&|and)?\\s*reverb|bass\\s*boost(?:ed)?|nightcore|daycore|8d(?:\\s*audio)?|extended(?:\\s*version)?|tik\\s*tok(?:\\s*(?:version|edit))?|(?:audio\\s*)?edit(?:ed)?|free\\s*(?:download|dl)|lyrics?'
const EDIT_TAGS = new RegExp(`\\b(?:${EDIT_WORDS})\\b`, 'gi')
/** Edits that change the speed: the overlay stretches the lyrics' times to match them. */
const SPEED_EDIT = /\b(sped\s*up|speed\s*up|spedup|slowed|nightcore|daycore)\b/i

function cleanTitle(title: string): string {
  return title
    .replace(/[([{][^)\]}]*(official|video|audio|lyrics?|visualizer|hd|4k|mv|clip|free|prod)[^)\]}]*[)\]}]/gi, ' ')
    .replace(new RegExp(`[([{][^)\\]}]*\\b(?:${EDIT_WORDS})\\b[^)\\]}]*[)\\]}]`, 'gi'), ' ')
    .replace(EDIT_TAGS, ' ')
    // "(prod. by X)" without brackets, and the decoration around the name.
    .replace(/\s(?:prod\.?|produced)\s+(?:by\s+)?.*$/i, ' ')
    .replace(/[|★☆♡♥❤✨🔥*~]+/gu, ' ')
    // Other decoration: symbols and emoji ("Nightcore ⇴ SONG NAME", "♪", "💔"), arrows.
    .replace(/[\p{So}\u2190-\u21FF\u27F0-\u27FF\u2900-\u297F\u2B00-\u2BFF]/gu, ' ')
    // What the removed words leave behind: "song name - sped up + bass boosted" became
    // "song name - +", and "(sped up)" an empty "()".
    .replace(/[([{][\s+&,/.:-]*[)\]}]/g, ' ')
    .replace(/(^|\s[-–—]\s|[([{])(?:\s*[+&,/])+\s*/g, '$1')
    .replace(/(?:\s*[+&,/])+(?=\s+[-–—]\s|\s*[)\]}]|\s*$)/g, '')
    .replace(/(?:\s+[-–—])+(?=\s+[-–—]\s)/g, '')
    .replace(/\s+/g, ' ')
    .replace(/^[\s\-–—:,.+&]+|[\s\-–—:,.+&]+$/g, '')
    .trim()
}

/** The name without anything in brackets ("song name (a subtitle)" → "song name"). */
function coreTitle(title: string): string {
  return title
    .replace(/[([{][^)\]}]*[)\]}]/g, ' ')
    .replace(/\s+/g, ' ')
    .replace(/^[\s\-–—:,.+&]+|[\s\-–—:,.+&]+$/g, '')
    .trim()
}

/**
 * Browser tabs often show "Artist - Song" as the title and the channel as the artist, and
 * re-uploads just as often "Song - Artist": both readings, "Artist - Song" first, or none if
 * the title doesn't look like that. A side that's only words in brackets isn't a name.
 */
function splitTitle(title: string): { artist: string; title: string }[] {
  const parts = cleanTitle(title)
    .split(/\s+[-–—]\s+/)
    .filter((part) => coreTitle(part).length > 0)
  if (parts.length < 2) return []
  const first = parts[0]
  const last = parts[parts.length - 1]
  return [
    { artist: first, title: parts.slice(1).join(' - ') },
    { artist: last, title: parts.slice(0, -1).join(' - ') }
  ]
}

/** Small capitals, which aren't letters' compatibility forms and so survive NFKC. */
const SMALL_CAPS: Record<string, string> = {
  ᴀ: 'a', ʙ: 'b', ᴄ: 'c', ᴅ: 'd', ᴇ: 'e', ꜰ: 'f', ɢ: 'g', ʜ: 'h', ɪ: 'i', ᴊ: 'j', ᴋ: 'k', ʟ: 'l', ᴍ: 'm',
  ɴ: 'n', ᴏ: 'o', ᴘ: 'p', ǫ: 'q', ʀ: 'r', ꜱ: 's', ᴛ: 't', ᴜ: 'u', ᴠ: 'v', ᴡ: 'w', ʏ: 'y', ᴢ: 'z'
}

/**
 * Names written in decorative letters ("𝔡𝔦𝔰𝔠𝔬𝔯𝔡", "𝐬𝐥𝐨𝐰𝐞𝐝", "ⓢⓛⓞⓦⓔⓓ", "ꜱʟᴏᴡᴇᴅ", full-width
 * "ｓｌｏｗｅｄ"), common in re-upload titles: back to plain ones, so they can be looked up.
 */
function plainLetters(text: string): string {
  return text.normalize('NFKC').replace(/[ᴀʙᴄᴅᴇꜰɢʜɪᴊᴋʟᴍɴᴏᴘǫʀꜱᴛᴜᴠᴡʏᴢ]/g, (letter) => SMALL_CAPS[letter] ?? letter)
}

/** One lookup in the log: what was asked, and what was found where. */
function describe(query: LyricsQuery, result: LyricsResult): string {
  const asked = `${JSON.stringify(query.title)} by ${JSON.stringify(query.artist)} (${Math.round(query.durationMs / 1000)} s)`
  if (result.status !== 'found') return `${asked}: ${result.status}`
  const song = result.song
  const what = song ? `${JSON.stringify(song.title)} by ${JSON.stringify(song.artist)}, ${song.durationS ?? '?'} s` : '?'
  const tempo = song?.bpm ? `, original ${song.bpm} BPM ${song.bpmDurationS ?? '?'} s` : ', no tempo'
  return `${asked}: ${result.synced ? 'synced' : 'plain'} from ${result.credit?.source ?? '?'}, ${result.guess ? 'closest match' : 'sure'}: ${what}${tempo}${result.speedEdit ? ', speed edit' : ''}`
}

export class LyricsLookup {
  private readonly cache = new Map<string, LyricsResult>()
  private readonly pending = new Map<string, Promise<LyricsResult>>()
  private lastRequestAt = 0
  private lastItunesAt = 0
  private readonly userAgent = `Music Overlayer/${app.getVersion()} (https://github.com/itxxxx/Music-Overlayer)`
  private readonly unison = new UnisonLyrics(this.userAgent)
  private readonly liriqo: LiriqoLyrics
  private readonly deezer = new DeezerTempo()

  /** `clientId`: this installation's stable random id (LiriQo asks for one). */
  constructor(clientId: string) {
    this.liriqo = new LiriqoLyrics(this.userAgent, clientId)
  }

  find(query: LyricsQuery): Promise<LyricsResult> {
    const title = plainLetters(query.title).trim()
    const artist = plainLetters(query.artist).trim()
    if (!title) return Promise.resolve(NONE)
    const key = `${normalizeForMatch(artist)}|${normalizeForMatch(title)}`
    const hit = this.cache.get(key)
    if (hit) {
      // Keep recently used entries at the end, so the oldest are dropped first.
      this.cache.delete(key)
      this.cache.set(key, hit)
      return Promise.resolve(hit)
    }
    const running = this.pending.get(key)
    if (running) return running
    const search = this.lookUp({ title, artist, album: plainLetters(query.album).trim(), durationMs: query.durationMs })
      .then((result) => this.withTempo(result, title))
      .catch((error: unknown): LyricsResult => {
        log('lyrics', `lookup failed: ${error instanceof Error ? error.message : String(error)}`)
        return { status: 'error', synced: false, lines: [] }
      })
      .then((result) => {
        this.pending.delete(key)
        log('lyrics', describe(query, result))
        // A failed request is worth trying again next time the song plays.
        if (result.status !== 'error') {
          this.cache.set(key, result)
          while (this.cache.size > CACHE_SIZE) this.cache.delete(this.cache.keys().next().value as string)
        }
        return result
      })
    this.pending.set(key, search)
    return search
  }

  /**
   * The original song's tempo (and length, if the lyrics didn't say) from Deezer, for synced
   * lyrics: the overlay compares it with the music's own beat to tell a sped up or slowed edit,
   * and how much faster or slower it is. Also marks titles that say they're an edit.
   */
  private async withTempo(result: LyricsResult, title: string): Promise<LyricsResult> {
    if (!result.synced) return result
    const edited: LyricsResult = { ...result, speedEdit: SPEED_EDIT.test(title) }
    const song = edited.song ?? { title: edited.guess?.title ?? cleanTitle(title), artist: edited.guess?.artist ?? '', durationS: null, bpm: null }
    if (!song.title || !song.artist) return { ...edited, song }
    const tempo = await this.deezer.find(song.title, song.artist, song.durationS).catch((error: unknown) => {
      log('lyrics', `Deezer: ${error instanceof Error ? error.message : String(error)}`)
      return null
    })
    if (!tempo) return { ...edited, song }
    return { ...edited, song: { ...song, bpm: tempo.bpm, bpmDurationS: tempo.durationS } }
  }

  /** null on "not found" (404); throws on anything else that went wrong. */
  private async request<T>(path: string, params: Record<string, string>): Promise<T | null> {
    const wait = this.lastRequestAt + MIN_GAP_MS - Date.now()
    if (wait > 0) await delay(wait)
    this.lastRequestAt = Date.now()
    const url = `${API}/${path}?${new URLSearchParams(params).toString()}`
    const response = await net.fetch(url, {
      signal: AbortSignal.timeout(TIMEOUT_MS),
      headers: { Accept: 'application/json', 'User-Agent': this.userAgent }
    })
    if (response.status === 404) return null
    // A request LRCLIB won't take (an odd name): nothing to find that way, not a failure.
    if (response.status === 400) {
      log('lyrics', `LRCLIB refused ${path} for ${JSON.stringify(params)}`)
      return null
    }
    if (!response.ok) throw new Error(`LRCLIB answered ${response.status}`)
    return (await response.json()) as T
  }

  private async lookUp(query: LyricsQuery): Promise<LyricsResult> {
    const length = query.durationMs > 0 ? Math.round(query.durationMs / 1000) : 0
    // A sped up or slowed edit is longer or shorter than the song: its length can't pick it.
    const speedEdit = SPEED_EDIT.test(query.title)
    const seconds = speedEdit ? 0 : length
    const artist = cleanArtist(query.artist)
    // Plain lyrics (or a guess) found on the way: used if no source has synced ones.
    let fallback: LyricsResult | null = null
    // A source that couldn't be reached: "error" (asked again later) rather than "none".
    let failed = false
    const keep = (result: LyricsResult): LyricsResult | null => {
      if (result.status === 'none') return null
      if (result.synced || result.status === 'instrumental') return result
      fallback ??= result
      return null
    }
    const lrclib = async <T>(path: string, params: Record<string, string>): Promise<T | null> => {
      try {
        return await this.request<T>(path, params)
      } catch (error) {
        failed = true
        log('lyrics', `LRCLIB: ${error instanceof Error ? error.message : String(error)}`)
        return null
      }
    }

    // 1. The exact track: LRCLIB matches the name, artist, album and length (within 2 s).
    if (artist && !speedEdit) {
      const params: Record<string, string> = { track_name: query.title, artist_name: artist }
      if (query.album) params.album_name = query.album
      if (seconds) params.duration = String(seconds)
      const record = await lrclib<LrclibRecord>('get', params)
      const found = record ? keep(resultOf(record)) : null
      if (found) return found
    }

    // 2. A search by cleaned-up name and artist, then (browser tabs) by "Artist - Song" and
    // "Song - Artist". Of those two, the reading LRCLIB has more records for is the right one:
    // a record with the names swapped exists for some songs ("505" by "Arctic Monkeys"), but one.
    const attempts: { title: string; artist: string }[] = []
    const title = cleanTitle(query.title)
    const search = async (attempt: { title: string; artist: string }): Promise<LrclibRecord[]> => {
      if (!attempt.title) return []
      const params: Record<string, string> = attempt.artist
        ? { track_name: attempt.title, artist_name: attempt.artist }
        : { q: attempt.title }
      const records = await lrclib<LrclibRecord[]>('search', params)
      return Array.isArray(records) ? this.matching(records, attempt, seconds) : []
    }
    if (artist) {
      attempts.push({ title, artist })
      const best = this.best(await search({ title, artist }), seconds)
      const found = best ? keep(resultOf(best)) : null
      if (found) return found
    }
    const readings = splitTitle(query.title)
    if (readings.length > 0) {
      const found = await Promise.all(readings.map(search))
      const order = found[1].length > found[0].length ? [1, 0] : [0, 1]
      for (const index of order) {
        attempts.push(readings[index])
        const best = this.best(found[index], seconds)
        const kept = best ? keep(resultOf(best)) : null
        if (kept) return kept
      }
    }

    // 3. The same song and artist on Unison, then LiriQo. Not with the uploader as the artist of
    // an edit ("Rasputin sped up" by "nightcore club"): a source that has the words echoes the
    // names it was asked for, so the song would never be known (step 4 finds it by name).
    for (const attempt of attempts) {
      if (speedEdit && attempt.artist === artist && attempt.title === title) continue
      const found = await this.askOthers({ title: attempt.title, artist: attempt.artist, album: query.album, seconds }, () => {
        failed = true
      })
      if (found) {
        const kept = keep(found)
        if (kept) return kept
      }
    }
    if (fallback) return fallback

    // 4. By the name alone: SoundCloud and re-uploads give the uploader as the artist (their channel name),
    // not the singer. Taken only when it can't be another song of the same name. The name as
    // written, then without what's in brackets ("song name (a subtitle)"), then each
    // side of "A - B" (one is the song, the other its singer).
    // (Compared as written: normalizing would drop the brackets and make two of them one.)
    const names = [title, coreTitle(title), ...readings.map((reading) => reading.title)].filter(
      (name, index, all) => normalizeForMatch(name).length >= 3 && all.findIndex((other) => other.toLowerCase() === name.toLowerCase()) === index
    )
    const guessed = (result: LyricsResult, song: string, singer: string): LyricsResult => ({ ...result, guess: { title: song, artist: singer } })
    let likely: { title: string; artist: string } | null = null
    for (const name of names) {
      const records = (await lrclib<LrclibRecord[]>('search', { q: name })) ?? []
      const best = Array.isArray(records) ? this.pickByName(records, name, `${query.title} ${query.artist}`, seconds) : null
      if (best) {
        const found = keep(resultOf(best))
        if (found) return found
      }

      // 5. Still not sure which song it is: the closest match, marked as a guess.
      const closest = await this.closest(Array.isArray(records) ? records : [], name, seconds)
      if (closest.record) {
        const result = guessed(resultOf(closest.record), closest.record.trackName ?? name, closest.record.artistName ?? '')
        if (result.synced) return result
        if (result.status !== 'none') fallback ??= result
      }
      const singer = closest.record?.artistName ?? closest.artist
      if (singer && !likely) likely = { title: closest.record?.trackName ?? name, artist: singer }
    }
    // LRCLIB has no synced lyrics for any of them: the other sources, for the likeliest song.
    if (likely) {
      const found = await this.askOthers({ title: likely.title, artist: likely.artist, album: '', seconds }, () => {
        failed = true
      })
      if (found?.synced) return guessed(found, likely.title, likely.artist)
      if (found && found.status !== 'none') fallback ??= guessed(found, likely.title, likely.artist)
    }
    if (fallback) return fallback
    if (failed) throw new Error("couldn't reach every lyrics source")
    return NONE
  }

  /**
   * Unison, then LiriQo, for a song and artist: the first synced lyrics, else the first plain
   * ones, else null. Only lyrics for that song and artist (and length, when known) count.
   */
  private async askOthers(query: ProviderQuery, onError: () => void): Promise<LyricsResult | null> {
    if (!query.title || !query.artist) return null
    let plain: LyricsResult | null = null
    const sources: [string, (q: ProviderQuery) => Promise<ProviderLyrics | null>][] = [
      ['Unison', (q) => this.unison.find(q)],
      ['LiriQo', (q) => this.liriqo.find(q)]
    ]
    for (const [name, find] of sources) {
      let lyrics: ProviderLyrics | null = null
      try {
        lyrics = await find(query)
      } catch (error) {
        onError()
        log('lyrics', `${name}: ${error instanceof Error ? error.message : String(error)}`)
        continue
      }
      if (!lyrics) continue
      // A source may answer with its nearest song: only this one counts.
      if (lyrics.title && !namesMatch(lyrics.title, query.title)) continue
      if (lyrics.artist && !namesMatch(lyrics.artist, query.artist)) continue
      if (query.seconds && lyrics.durationS && Math.abs(lyrics.durationS - query.seconds) > DURATION_SLACK_S) continue
      const result = providerResult(lyrics, query)
      if (result.synced || result.status === 'instrumental') return result
      if (result.status !== 'none') plain ??= result
    }
    return plain
  }

  /**
   * The likeliest record for a song name several artists share: higher on iTunes (popularity),
   * more often on LRCLIB, the same length (not an edit), synced, the exact name. If LRCLIB's
   * search had none of these, iTunes' most popular song of that name is asked for directly.
   */
  private async closest(records: LrclibRecord[], title: string, seconds: number): Promise<{ record: LrclibRecord | null; artist: string | null }> {
    const songs = await this.itunesSongs(title).catch((): ItunesSong[] => [])
    const name = normalizeForMatch(title)
    const hasLyrics = (record: LrclibRecord): boolean => Boolean(record.syncedLyrics?.trim() || record.plainLyrics?.trim())
    const sameSong = (record: LrclibRecord): boolean => namesMatch(record.trackName ?? '', title) && hasLyrics(record)
    let candidates = records.filter(sameSong)
    const popular = songs.filter((song) => namesMatch(song.trackName ?? '', title) && song.artistName)

    // The most popular song of that name isn't in the search: ask LRCLIB for it by its artist.
    const top = popular[0]
    if (top?.artistName && !candidates.some((record) => namesMatch(record.artistName ?? '', top.artistName ?? ''))) {
      // LRCLIB unreachable: the other sources can still be asked for this artist's song.
      const found = await this.request<LrclibRecord[]>('search', { track_name: title, artist_name: top.artistName }).catch(() => null)
      if (Array.isArray(found)) candidates = [...candidates, ...found.filter(sameSong)]
    }
    if (candidates.length === 0) return { record: null, artist: top?.artistName ?? null }

    const artistOf = (record: LrclibRecord): string => normalizeForMatch(record.artistName ?? '')
    const counts = new Map<string, number>()
    for (const record of candidates) counts.set(artistOf(record), (counts.get(artistOf(record)) ?? 0) + 1)
    const score = (record: LrclibRecord): number => {
      const rank = popular.findIndex((song) => namesMatch(song.artistName ?? '', record.artistName ?? ''))
      let total = rank < 0 ? 10 : rank
      total -= 2 * Math.min(3, counts.get(artistOf(record)) ?? 0)
      if (normalizeForMatch(record.trackName ?? '') !== name) total += 3
      if (!record.syncedLyrics?.trim()) total += 2
      // The same length is the same version: another one (radio edit, longer intro) is out of sync.
      if (seconds && typeof record.duration === 'number') {
        const off = Math.abs(record.duration - seconds)
        total += off <= 3 ? -5 : Math.min(8, off / 4)
      }
      return total
    }
    const best = [...candidates].sort((a, b) => score(a) - score(b))[0]
    log('lyrics', `no sure match, using the closest one (${candidates.length} candidates)`)
    return { record: best, artist: best.artistName ?? top?.artistName ?? null }
  }

  /** Songs of that name on iTunes, most popular first. */
  private async itunesSongs(title: string): Promise<ItunesSong[]> {
    const wait = this.lastItunesAt + ITUNES_GAP_MS - Date.now()
    if (wait > 0) await delay(wait)
    this.lastItunesAt = Date.now()
    const url = `${ITUNES_URL}?term=${encodeURIComponent(title.slice(0, 150))}&media=music&entity=song&limit=10`
    const response = await net.fetch(url, { signal: AbortSignal.timeout(TIMEOUT_MS), headers: { Accept: 'application/json' } })
    if (!response.ok) return []
    const data = (await response.json()) as { results?: ItunesSong[] }
    return Array.isArray(data.results) ? data.results : []
  }

  /**
   * A record found by its name alone, or null when nothing says which song of that name it is:
   * the artist written in the title or uploader name, or (not an edit) a single artist with the
   * right length. One artist alone isn't enough: a search for a short word ("home") mostly finds
   * artists of that name. Those go to the closest match instead, marked as a guess.
   */
  private pickByName(records: LrclibRecord[], title: string, context: string, seconds: number): LrclibRecord | null {
    const name = normalizeForMatch(title)
    const withLyrics = records.filter((record) => record.instrumental || Boolean(record.syncedLyrics?.trim() || record.plainLyrics?.trim()))
    const trackOf = (record: LrclibRecord): string => normalizeForMatch(record.trackName ?? '')
    const artistOf = (record: LrclibRecord): string => normalizeForMatch(record.artistName ?? '')
    const best = (list: LrclibRecord[]): LrclibRecord =>
      [...list].sort((a, b) => (a.syncedLyrics?.trim() ? 0 : 1) - (b.syncedLyrics?.trim() ? 0 : 1))[0]
    const single = (list: LrclibRecord[]): boolean => new Set(list.map(artistOf)).size === 1

    // Both the song and its singer written in the title or the uploader's name ("song name
    // singer name sped up").
    const words = ` ${normalizeForMatch(context)} `
    const named = withLyrics.filter((record) => {
      const track = trackOf(record)
      const artist = artistOf(record)
      if (track.length < 3 || artist.length < 3 || !words.includes(` ${track} `)) return false
      return words.replace(` ${track} `, ' ').includes(` ${artist} `)
    })
    if (named.length > 0 && single(named)) return best(named)

    const usable = withLyrics.filter((record) => trackOf(record) === name)
    if (usable.length === 0) return null
    if (seconds) {
      const timed = usable.filter((record) => typeof record.duration === 'number' && Math.abs(record.duration - seconds) <= 2)
      if (timed.length > 0 && single(timed)) return best(timed)
    }
    return null
  }

  /** The records that really are this song (and length, when known), with lyrics. */
  private matching(records: LrclibRecord[], wanted: { title: string; artist: string }, seconds: number): LrclibRecord[] {
    return records.filter((record) => {
      if (!namesMatch(record.trackName ?? '', wanted.title)) return false
      if (wanted.artist && !namesMatch(record.artistName ?? '', wanted.artist)) return false
      if (seconds && typeof record.duration === 'number' && Math.abs(record.duration - seconds) > DURATION_SLACK_S) return false
      return record.instrumental || Boolean(record.syncedLyrics?.trim() || record.plainLyrics?.trim())
    })
  }

  /** Of those, synced and closest in length first. */
  private best(records: LrclibRecord[], seconds: number): LrclibRecord | null {
    const score = (record: LrclibRecord): number =>
      (record.syncedLyrics?.trim() ? 0 : 100) + (seconds && typeof record.duration === 'number' ? Math.abs(record.duration - seconds) : 0)
    return [...records].sort((a, b) => score(a) - score(b))[0] ?? null
  }
}
