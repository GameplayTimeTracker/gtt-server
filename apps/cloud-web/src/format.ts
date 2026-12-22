// Dates in the user's locale and time zone.

/** The locale data of British English has one four-letter month, "Sept". Every other month has three letters. */
const withShortMonth = (format: Intl.DateTimeFormat, date: Date): string =>
  format.format(date).replace(/\bSept\b/, 'Sep')

const formatter = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' })

/** An RFC 3339 timestamp as local text. A value that is not a date comes back as it is. */
export function formatDateTime(value: string | null | undefined): string {
  if (!value) return ''
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? value : withShortMonth(formatter, date)
}

const MINUTE = 60
const HOUR = 3600

/** Playtime for people: `12 h 5 m`, `5 m`, `< 1 m` or `0 m`. */
export function formatDuration(totalSeconds: number): string {
  const seconds = Number.isFinite(totalSeconds) ? Math.max(0, Math.floor(totalSeconds)) : 0
  if (seconds === 0) return '0 m'
  if (seconds < MINUTE) return '< 1 m'
  const hours = Math.floor(seconds / HOUR)
  const minutes = Math.floor((seconds % HOUR) / MINUTE)
  return hours > 0 ? `${hours} h ${minutes} m` : `${minutes} m`
}

/** The seconds between two RFC 3339 timestamps (0 when one is not a date or the order is wrong). */
export function secondsBetween(start: string, end: string): number {
  const seconds = (Date.parse(end) - Date.parse(start)) / 1000
  return Number.isFinite(seconds) ? Math.max(0, seconds) : 0
}

const dayFormatter = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' })

/** A `YYYY-MM-DD` calendar day as local text. It is read as a local date, so the zone never moves it. */
export function formatDay(day: string): string {
  const [y, m, d] = day.split('-').map(Number)
  if (!y || !m || !d) return day
  return withShortMonth(dayFormatter, new Date(y, m - 1, d))
}

const pad = (n: number): string => String(n).padStart(2, '0')

/** A local calendar day as `YYYY-MM-DD`. */
export function localDay(date: Date): string {
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`
}

/** The browser's IANA time zone. */
export const browserTimeZone = (): string => Intl.DateTimeFormat().resolvedOptions().timeZone

/** A number with its noun: `1 session`, `2 sessions`. */
export const counted = (count: number, noun: string): string =>
  `${count} ${noun}${count === 1 ? '' : 's'}`

const UNITS = ['KiB', 'MiB', 'GiB', 'TiB'] as const

/** A size in bytes with binary units: `0 B`, `512 B`, `1.5 KiB`, `12 MiB`, `4.2 GiB`. One decimal below 10. */
export function formatBytes(bytes: number): string {
  const size = Number.isFinite(bytes) ? Math.max(0, bytes) : 0
  if (size < 1024) return `${Math.floor(size)} B`
  let value = size / 1024
  let unit = 0
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024
    unit += 1
  }
  const text = value < 10 ? String(Math.round(value * 10) / 10) : String(Math.round(value))
  return `${text} ${UNITS[unit]}`
}

const TRIGGERS: Record<string, string> = {
  auto: 'Automatic',
  manual: 'Manual',
  pre_restore: 'Before a restore',
  cloud_restore: 'Before a restore from the cloud',
}

/** What made a snapshot, for people. A trigger from a newer server shows as it is. */
export const triggerLabel = (trigger: string): string => TRIGGERS[trigger] ?? trigger

const clockFormatter = new Intl.DateTimeFormat(undefined, {
  hour: '2-digit',
  minute: '2-digit',
  hourCycle: 'h23',
})

/** The time of day in local time, such as `18:30`. */
export function formatClock(value: string): string {
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? value : clockFormatter.format(date)
}

/** `18:30` when `value` is on the same local day as `now`, else the date and the time. */
export function formatUntil(value: string, now: Date = new Date()): string {
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value
  return localDay(date) === localDay(now) ? formatClock(value) : formatDateTime(value)
}

/** The name that other users see: the display name, else the username. */
export const publicName = (user: { username: string; display_name?: string | null }): string =>
  user.display_name?.trim() ? user.display_name : user.username

/** One or two capital letters for the avatar placeholder: the first letters of the first two words. */
export function initials(name: string): string {
  const words = name.trim().split(/\s+/).filter(Boolean)
  if (words.length === 0) return '?'
  const letters =
    words.length === 1
      ? Array.from(words[0]!).slice(0, 2)
      : words.slice(0, 2).map((w) => Array.from(w)[0]!)
  return letters.join('').toUpperCase()
}

const STORED_SIZES = [64, 128, 256, 512] as const

/** The stored picture size to load for an avatar shown `cssSize` CSS pixels wide: the smallest one that is at least twice as big. */
export function avatarSize(cssSize: number): number {
  return STORED_SIZES.find((size) => size >= cssSize * 2) ?? 512
}
