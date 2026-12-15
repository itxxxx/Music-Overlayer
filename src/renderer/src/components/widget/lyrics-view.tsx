import { Blend, ChevronLeft, ChevronRight, LoaderCircle, X } from 'lucide-react'
import { useEffect, useLayoutEffect, useRef } from 'react'
import { CoverArt } from '@/components/ui/cover-art'
import type { LyricsCredit } from '../../../../shared/types'
import type { LyricsState } from '@/hooks/use-lyrics'
import type { Palette } from '@/lib/palette'
import { cn } from '@/lib/utils'

/** The big lyrics' height: most of what the card may take (GEOMETRY.cardMaxHeight). */
export const LYRICS_VIEW_HEIGHT = 440
/** Scrolling by hand stops the lyrics following the song for this long. */
const MANUAL_SCROLL_HOLD_MS = 3500
/** One press of Sooner/Later moves the lyrics this much; held down, it keeps going. */
const NUDGE_MS = 250
const NUDGE_REPEAT_DELAY_MS = 380
const NUDGE_REPEAT_MS = 90

interface LyricsViewProps {
  lyrics: LyricsState
  /** The line being sung, or -1. */
  current: number
  title: string
  artist: string
  cover: string | null
  palette: Palette
  /** The view is showing (it follows the song only then). */
  open: boolean
  canSeek: boolean
  /** Jumps the song to where this line is sung (the sync nudge is taken off by the caller). */
  onSeek(timeMs: number): void
  /** How far the user moved this song's lyrics (ms, positive: sooner), and a way to change it. */
  offsetMs: number
  onOffset(offsetMs: number): void
  /** How much faster (>1) or slower the track plays than the lyrics' times (a sped up or slowed edit). */
  speed?: number
  onClose(): void
  /** The lyrics size setting (LYRICS_SIZES): 1 is the normal size. */
  scale?: number
  /** Shown without the card behind it: the words get a shadow to stay readable on anything. */
  seeThrough?: boolean
  onSeeThrough?(on: boolean): void
}

/** Readable white text over any background (the see-through view). */
const SEE_THROUGH_SHADOW = '0 1px 2px rgba(0,0,0,0.9), 0 0 6px rgba(0,0,0,0.6), 0 0 16px rgba(0,0,0,0.45)'

/**
 * All the words, Spotify-style: big lines, the one being sung lit up, the rest dimmed, and the
 * list scrolling along with the song. Clicking a synced line jumps there.
 */
export function LyricsView({ lyrics, current, title, artist, cover, palette, open, canSeek, onSeek, offsetMs, onOffset, onClose, speed = 1, scale = 1, seeThrough = false, onSeeThrough }: LyricsViewProps) {
  // Synced lines are big, plain text a bit smaller: font size and line height (px), times the setting.
  const px = (value: number) => `${Math.round(value * scale * 10) / 10}px`
  const lineSize = lyrics.synced ? { fontSize: px(21), lineHeight: px(27) } : { fontSize: px(16), lineHeight: px(23) }
  const listRef = useRef<HTMLDivElement>(null)
  const lineRefs = useRef<(HTMLElement | null)[]>([])
  const manualUntil = useRef(0)
  const { synced, lines, status, guess, credit } = lyrics

  // Escape goes back to the short lyrics (when the window has the keyboard at all).
  useEffect(() => {
    if (!open) return
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [open, onClose])

  // A new song starts at the top.
  useLayoutEffect(() => {
    manualUntil.current = 0
    listRef.current?.scrollTo({ top: 0 })
  }, [lines])

  // Follow the song: the line being sung sits a third of the way down.
  useLayoutEffect(() => {
    const list = listRef.current
    if (!open || !list || !synced) return
    if (Date.now() < manualUntil.current) return
    const line = current >= 0 ? lineRefs.current[current] : null
    const top = line ? line.offsetTop - list.clientHeight * 0.34 + line.offsetHeight / 2 : 0
    list.scrollTo({ top: Math.max(0, top), behavior: list.scrollTop === 0 && current <= 0 ? 'auto' : 'smooth' })
  }, [current, open, synced, lines, scale])

  const message =
    status === 'loading'
      ? null
      : status === 'instrumental'
        ? '♪  Instrumental'
        : status === 'none'
          ? 'No lyrics found for this song'
          : status === 'error'
            ? "Couldn't reach LRCLIB. Lyrics come back once you're online."
            : status === 'off'
              ? 'Nothing playing'
              : null

  return (
    <div className="flex flex-col p-3" style={{ height: LYRICS_VIEW_HEIGHT, textShadow: seeThrough ? SEE_THROUGH_SHADOW : undefined }}>
      <div className="flex h-9 shrink-0 items-center gap-2.5">
        <CoverArt src={cover} className="size-9 shrink-0 rounded-[10px]" iconClassName="size-4" />
        <div className="min-w-0 flex-1">
          <p className="truncate text-[13.5px] font-extrabold leading-[18px] tracking-[-0.01em]">{title}</p>
          <p className="truncate text-[11.5px] font-semibold leading-4 text-white/55">{artist}</p>
        </div>
        {onSeeThrough && (
          <button
            type="button"
            data-no-drag
            onClick={() => onSeeThrough(!seeThrough)}
            aria-label={seeThrough ? 'Show the card behind the lyrics' : 'See-through: only the words'}
            aria-pressed={seeThrough}
            title={seeThrough ? 'Show the card behind the lyrics' : 'See-through: only the words'}
            className={cn(
              'grid size-8 shrink-0 place-items-center rounded-full text-white transition-colors',
              seeThrough ? 'bg-white/25 hover:bg-white/35' : 'bg-white/10 hover:bg-white/18'
            )}
          >
            <Blend className="size-[16px]" strokeWidth={2.5} />
          </button>
        )}
        <button
          type="button"
          data-no-drag
          onClick={onClose}
          aria-label="Close the lyrics"
          title="Close the lyrics"
          className={cn(
            'grid size-8 shrink-0 place-items-center rounded-full text-white transition-colors',
            seeThrough ? 'bg-black/35 hover:bg-black/50' : 'bg-white/10 hover:bg-white/18'
          )}
        >
          <X className="size-[17px]" strokeWidth={2.6} />
        </button>
      </div>

      <div
        ref={listRef}
        data-no-drag
        className="scrollbar-none relative mt-2 min-h-0 flex-1 overflow-y-auto overscroll-contain"
        style={{
          maskImage: 'linear-gradient(180deg, transparent 0, #000 28px, #000 calc(100% - 44px), transparent 100%)'
        }}
        onWheel={() => {
          manualUntil.current = Date.now() + MANUAL_SCROLL_HOLD_MS
        }}
      >
        {status === 'loading' && (
          <div className="grid h-full place-items-center">
            <LoaderCircle className="size-6 animate-spin text-white/45" strokeWidth={2.4} />
          </div>
        )}
        {message && <div className="grid h-full place-items-center px-6 text-center text-[14px] font-bold leading-5 text-white/50">{message}</div>}
        {status === 'found' && (
          <div className={cn('px-1.5', synced ? 'pb-[55%] pt-6' : 'pb-10 pt-5')}>
            {guess && (
              <p className="mb-4 truncate text-[11px] font-bold leading-4 text-white/40" title={`Closest match: ${guess.title} by ${guess.artist}`}>
                <span className="uppercase tracking-[0.08em] text-white/30">Closest match · </span>
                {guess.title} – {guess.artist}
              </p>
            )}
            {synced && speed !== 1 && (
              <p className="mb-4 text-[11px] font-bold leading-4 text-white/40" title="The timing was stretched to this version's speed, found from its beat and length">
                <span className="uppercase tracking-[0.08em] text-white/30">{speed > 1 ? 'Sped up' : 'Slowed'} · </span>
                timed for {speed.toFixed(2).replace(/0$/, '')}× speed
              </p>
            )}
            {!synced && <p className="mb-4 text-[11px] font-bold uppercase tracking-[0.08em] text-white/35">Not synced to the song</p>}
            {lines.map((line, index) => {
              const state = !synced ? 'plain' : index === current ? 'current' : index < current ? 'past' : 'future'
              const seekable = synced && canSeek
              const text = line.text || (synced ? '♪' : '')
              if (!synced && !text) return <div key={index} className="h-4" aria-hidden />
              return (
                <p
                  key={index}
                  ref={(element) => {
                    lineRefs.current[index] = element
                  }}
                  onClick={seekable ? () => onSeek(line.timeMs) : undefined}
                  className={cn(
                    'origin-left break-words transition-[color,transform,opacity] duration-300 ease-out',
                    synced
                      ? 'mb-3.5 font-extrabold tracking-[-0.015em]'
                      : 'mb-1.5 font-bold text-white/85',
                    state === 'current' && 'scale-[1.02] text-white',
                    state === 'past' && 'text-white/50',
                    state === 'future' && 'text-white/30',
                    seekable && state !== 'current' && 'hover:text-white/75'
                  )}
                  style={state === 'current' ? { ...lineSize, textShadow: `0 0 18px ${palette.tint.replace(/\)$/, ' / 0.35)')}` } : lineSize}
                >
                  {text}
                </p>
              )
            })}
            {credit && <CreditLine credit={credit} />}
          </div>
        )}
      </div>

      {status === 'found' && synced ? (
        <SyncNudge offsetMs={offsetMs} onOffset={onOffset} />
      ) : (
        <p className="-mb-1 mt-1.5 shrink-0 text-center text-[10px] font-semibold leading-3 tracking-[0.02em] text-white/30">
          {credit ? `Lyrics from ${credit.source}` : 'Lyrics from LRCLIB, Unison and LiriQo'}
        </p>
      )}
    </div>
  )
}

/**
 * Under the last line: where the lyrics come from, and who submitted them when the source says
 * (Unison asks apps to show both, linked to their pages).
 */
function CreditLine({ credit }: { credit: LyricsCredit }) {
  const link = (label: string, url?: string) =>
    url ? (
      <button type="button" data-no-drag className="font-bold text-white/60 underline-offset-2 hover:text-white hover:underline" onClick={() => window.musicWidget.lyrics.openCredit(url)}>
        {label}
      </button>
    ) : (
      <span className="font-bold text-white/60">{label}</span>
    )
  return (
    <p className="mt-6 text-[11px] font-semibold leading-4 text-white/40">
      Lyrics from {link(credit.source, credit.sourceUrl)}
      {credit.by && (
        <>
          {credit.source === 'Unison' ? ' · submitted by ' : ' · '}
          {link(credit.by, credit.byUrl)}
        </>
      )}
    </p>
  )
}

function formatOffset(offsetMs: number): string {
  if (offsetMs === 0) return 'In sync'
  const seconds = (Math.abs(offsetMs) / 1000).toFixed(2).replace(/0$/, '')
  return `${seconds}s ${offsetMs > 0 ? 'sooner' : 'later'}`
}

/**
 * Lyrics running early or late (another version of the song: an edit, a longer intro): move
 * them sooner or later, a quarter second a press, kept for this song. The middle puts them back.
 */
function SyncNudge({ offsetMs, onOffset }: { offsetMs: number; onOffset(offsetMs: number): void }) {
  const latest = useRef(offsetMs)
  latest.current = offsetMs
  const timer = useRef(0)
  const stop = () => window.clearTimeout(timer.current)
  useEffect(() => stop, [])
  const press = (step: number) => {
    stop()
    const nudge = (delay: number) => {
      latest.current += step
      onOffset(latest.current)
      timer.current = window.setTimeout(() => nudge(NUDGE_REPEAT_MS), delay)
    }
    nudge(NUDGE_REPEAT_DELAY_MS)
  }
  const button = 'grid h-6 place-items-center rounded-full px-2 text-[10.5px] font-bold text-white/60 transition-colors hover:bg-white/12 hover:text-white'

  return (
    <div data-no-drag className="-mb-1 mt-1.5 flex h-6 shrink-0 items-center justify-center gap-1">
      <button type="button" title="Lyrics too early: show them later" className={cn(button, 'flex gap-0.5')} onPointerDown={() => press(-NUDGE_MS)} onPointerUp={stop} onPointerLeave={stop}>
        <ChevronLeft className="size-3.5" strokeWidth={2.6} />
        Later
      </button>
      <button
        type="button"
        title={offsetMs === 0 ? 'Lyrics out of sync? Move them sooner or later' : 'Put the lyrics back where they were'}
        onClick={() => onOffset(0)}
        disabled={offsetMs === 0}
        className={cn('min-w-[86px] rounded-full px-2 text-center text-[10.5px] font-bold tabular-nums leading-6', offsetMs === 0 ? 'text-white/35' : 'text-white/80 hover:bg-white/12')}
      >
        {formatOffset(offsetMs)}
      </button>
      <button type="button" title="Lyrics too late: show them sooner" className={cn(button, 'flex gap-0.5')} onPointerDown={() => press(NUDGE_MS)} onPointerUp={stop} onPointerLeave={stop}>
        Sooner
        <ChevronRight className="size-3.5" strokeWidth={2.6} />
      </button>
    </div>
  )
}
