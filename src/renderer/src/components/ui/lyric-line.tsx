import { AnimatePresence, motion } from 'framer-motion'
import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type MouseEvent as ReactMouseEvent } from 'react'
import { cn } from '@/lib/utils'

/** Springy enough to overshoot a little: the line "bounces out" on hover and back on leave. */
const BOUNCE = { type: 'spring', stiffness: 520, damping: 14, mass: 0.7 } as const
const HOVER_SCALE = 1.07
/** The box grows to a second line and back without a bounce. */
const GROW = { type: 'spring', stiffness: 380, damping: 36 } as const
/** A long line wraps onto this many lines before its font gets smaller. */
const MAX_LINES = 2

export interface LyricLineProps {
  /** Changes with every line, so a new line animates in (the same words twice still do). */
  lineKey: string
  text: string
  /** A status or a pause ("♪"), not words: dimmer. */
  faint?: boolean
  /** "card": inside the open card. "floating": by the pill, straight on the desktop, no box. */
  variant: 'card' | 'floating'
  /** Accent for the hover glow. */
  tint: string
  /** The lyrics size setting (LYRICS_SIZES): 1 is the normal size. */
  scale?: number
  /** How many lines the words take now (1 or 2), for a parent that makes room for them. */
  onRows?(rows: number): void
  /** Opens the big lyrics. Without it the line can't be clicked or hovered. */
  onOpen?(): void
  onMouseEnter?(event: ReactMouseEvent<HTMLElement>): void
  onMouseLeave?(event: ReactMouseEvent<HTMLElement>): void
  onMouseMove?(event: ReactMouseEvent<HTMLElement>): void
  className?: string
}

const SIZES = {
  // Font size (px), the smallest a line too long for two lines may shrink to before it's cut,
  // and the height of one line.
  card: { base: 15, min: 11.5, height: 24 },
  floating: { base: 17.5, min: 12.5, height: 27 }
} as const

/**
 * The line being sung, as wide as the card or pill and never wider: a long line wraps onto a
 * second line (the box grows to fit it), and only one too long for two gets a smaller font, then
 * an ellipsis. A new line rises in as the old one rises out. `grow`: which way a second line
 * goes, "down" (the box's top stays put) or "up" (its bottom does, above the pill).
 */
export function LyricLine({ lineKey, text, faint, variant, tint, scale = 1, onRows, onOpen, onMouseEnter, onMouseLeave, onMouseMove, className }: LyricLineProps) {
  const size = scaledSize(variant, scale)
  const floating = variant === 'floating'
  const [hovered, setHovered] = useState(false)
  // How many lines the words take (1 or 2): the box is that tall.
  const [rows, setRows] = useState(1)
  useEffect(() => onRows?.(rows), [rows, onRows])
  const interactive = Boolean(onOpen)

  return (
    <motion.button
      type="button"
      data-no-drag
      disabled={!interactive}
      title={interactive ? 'Show all the lyrics' : undefined}
      aria-label={interactive ? `Lyrics: ${text}. Show all the lyrics` : undefined}
      onClick={(event) => {
        event.stopPropagation()
        onOpen?.()
      }}
      onMouseEnter={(event) => {
        if (interactive) setHovered(true)
        onMouseEnter?.(event)
      }}
      onMouseLeave={(event) => {
        setHovered(false)
        onMouseLeave?.(event)
      }}
      onMouseMove={onMouseMove}
      className={cn('relative block w-full overflow-visible text-center outline-none disabled:cursor-default', className)}
      style={{ height: size.height }}
      initial={false}
      animate={{ scale: hovered ? HOVER_SCALE : 1, height: size.height * rows }}
      transition={{ scale: BOUNCE, height: GROW }}
    >
      <AnimatePresence initial={false}>
        <motion.span
          key={lineKey}
          className="absolute inset-0 flex items-center justify-center"
          initial={{ opacity: 0, y: 9, filter: 'blur(3px)' }}
          animate={{ opacity: 1, y: 0, filter: 'blur(0px)', transitionEnd: { filter: 'none' } }}
          exit={{ opacity: 0, y: -9, filter: 'blur(3px)' }}
          transition={{ duration: 0.32, ease: [0.22, 1, 0.36, 1] }}
        >
          <FitText
            text={text}
            base={size.base}
            min={size.min}
            lineHeight={size.height}
            onRows={setRows}
            className={cn(
              'font-extrabold tracking-[-0.01em] transition-[color,text-shadow] duration-200',
              faint ? 'text-white/45' : hovered ? 'text-white' : floating ? 'text-white/[0.93]' : 'text-white/85'
            )}
            style={{
              textShadow: floating
                ? hovered
                  ? `0 1px 2px rgb(0 0 0 / 0.9), 0 0 14px ${tint}`
                  : '0 1px 2px rgb(0 0 0 / 0.85), 0 0 10px rgb(0 0 0 / 0.55)'
                : hovered
                  ? `0 0 12px ${withAlpha(tint, 0.55)}`
                  : 'none'
            }}
          />
        </motion.span>
      </AnimatePresence>
    </motion.button>
  )
}

/** The line's font sizes and height at a lyrics size (the floating line's box uses the height too). */
export function scaledSize(variant: LyricLineProps['variant'], scale: number): { base: number; min: number; height: number } {
  const size = SIZES[variant]
  return {
    base: Math.round(size.base * scale * 10) / 10,
    min: Math.round(size.min * scale * 10) / 10,
    height: Math.round(size.height * scale)
  }
}

/** "hsl(262 90% 86%)" -> "hsl(262 90% 86% / 0.55)". Other colours are left as they are. */
function withAlpha(color: string, alpha: number): string {
  return color.startsWith('hsl(') && !color.includes('/') ? color.replace(/\)$/, ` / ${alpha})`) : color
}

/**
 * Text that fits its box's width: one line if it can, else wrapped onto two (split evenly, so
 * the second line isn't a lone word), and only then a smaller font, down to `min`, and an
 * ellipsis. Tells `onRows` how many lines it takes.
 */
function FitText({
  text,
  base,
  min,
  lineHeight,
  onRows,
  className,
  style
}: {
  text: string
  base: number
  min: number
  lineHeight: number
  onRows(rows: number): void
  className?: string
  style?: CSSProperties
}) {
  const ref = useRef<HTMLSpanElement>(null)
  const [fit, setFit] = useState({ fontSize: base, rows: 1 })

  useLayoutEffect(() => {
    const element = ref.current
    const box = element?.parentElement
    if (!element || !box) return
    let measuredWidth = -1
    const measure = () => {
      const room = box.clientWidth
      // Only a new width changes the fit: the box's height follows the rows (and the line on its
      // way out must not resize it for the one coming in).
      if (room === measuredWidth) return
      measuredWidth = room
      // Measured with styles of its own, whatever the classes of the last fit say.
      const { style } = element
      style.display = 'block'
      style.overflow = 'visible'
      style.fontSize = `${base}px`
      style.whiteSpace = 'nowrap'
      const oneLine = element.scrollWidth <= room || room <= 0
      style.whiteSpace = 'normal'
      let fontSize = base
      if (!oneLine) {
        // Two lines at the normal size; smaller only while that still overflows.
        const tallest = lineHeight * MAX_LINES + 1
        while (fontSize > min && element.scrollHeight > tallest) {
          fontSize = Math.max(min, Math.round((fontSize - 0.5) * 10) / 10)
          element.style.fontSize = `${fontSize}px`
        }
      }
      style.display = ''
      style.overflow = ''
      style.whiteSpace = ''
      style.fontSize = `${fontSize}px`
      const rows = oneLine ? 1 : MAX_LINES
      setFit((previous) => (previous.fontSize === fontSize && previous.rows === rows ? previous : { fontSize, rows }))
      onRows(rows)
    }
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(box)
    return () => observer.disconnect()
  }, [text, base, min, lineHeight, onRows])

  return (
    <span
      ref={ref}
      className={cn('max-w-full break-words px-1', fit.rows === 1 ? 'block truncate whitespace-nowrap' : 'line-clamp-2', className)}
      style={{ ...style, fontSize: fit.fontSize, lineHeight: `${lineHeight}px`, textWrap: 'balance' }}
    >
      {text}
    </span>
  )
}
