// The first day of a week in the web UI, which has no setting for it (the desktop has `stats.week_start`): the one of
// the browser's locale where the browser tells it, else Monday.
import { DEFAULT_WEEK_START, type WeekStart } from '@gtt/ui/chart'

/** `Intl.Locale` week info: a method in newer engines, a property in older ones, and missing in some. */
type WeekLocale = Intl.Locale & {
  getWeekInfo?: () => { firstDay?: number }
  weekInfo?: { firstDay?: number }
}

/** The days that the server knows, by their ISO number: 1 is Monday, 7 is Sunday. */
const BY_ISO_DAY: Record<number, WeekStart> = { 1: 'monday', 6: 'saturday', 7: 'sunday' }

export function browserWeekStart(language: string = navigator.language): WeekStart {
  try {
    const locale = new Intl.Locale(language) as WeekLocale
    const day = (locale.getWeekInfo?.() ?? locale.weekInfo)?.firstDay
    // A locale whose week starts on another day, such as Friday, gets Monday.
    return BY_ISO_DAY[day ?? 0] ?? DEFAULT_WEEK_START
  } catch {
    // A language tag that `Intl` refuses.
    return DEFAULT_WEEK_START
  }
}
