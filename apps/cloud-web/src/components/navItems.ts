// The items of the main navigation: a page, its icon and the pages below it. The header and the side menu show the same
// list. An item shows when the user can open its page; the server decides what they may do.
import BroadcastIcon from '@gtt/ui/icons/broadcast.svg?component'
import ChartIcon from '@gtt/ui/icons/chart.svg?component'
import ClockIcon from '@gtt/ui/icons/clock.svg?component'
import GamepadIcon from '@gtt/ui/icons/gamepad.svg?component'
import HardDriveIcon from '@gtt/ui/icons/hard-drive.svg?component'
import MonitorIcon from '@gtt/ui/icons/monitor.svg?component'
import SettingsIcon from '@gtt/ui/icons/settings.svg?component'
import ShieldIcon from '@gtt/ui/icons/shield.svg?component'
import TrophyIcon from '@gtt/ui/icons/trophy.svg?component'
import UserIcon from '@gtt/ui/icons/user.svg?component'
import type { Component } from 'vue'
import type { User } from '../api/bindings'
import { adminHome, VIEW_PUBLIC } from '../guard'
import type { routes } from '../routes'
import { hasPermission } from '../stores/session'

type Name = keyof typeof routes
/** The pages that need no parameter. */
type Target = Exclude<Name, 'game' | 'save' | 'adminUserSaves' | 'user'>

export interface NavItem {
  to: Target
  label: string
  icon: Component
  /** The pages under this one, which mark the item as the current section. */
  below?: readonly Name[]
}

const ADMIN_PAGES: readonly Name[] = [
  'adminUsers',
  'adminInvites',
  'adminStorage',
  'adminUserSaves',
  'adminSettings',
  'adminSgdb',
  'adminCatalog',
  'adminAudit',
]

export function navItems(user: User): NavItem[] {
  const items: NavItem[] = [
    { to: 'games', label: 'Games', icon: GamepadIcon, below: ['game'] },
    { to: 'saves', label: 'Saves', icon: HardDriveIcon, below: ['save', 'savesTrash'] },
    { to: 'sessions', label: 'Sessions', icon: ClockIcon },
    { to: 'stats', label: 'Stats', icon: ChartIcon },
  ]
  if (hasPermission(user, VIEW_PUBLIC)) {
    items.push(
      { to: 'feed', label: 'Now playing', icon: BroadcastIcon },
      { to: 'rankings', label: 'Rankings', icon: TrophyIcon, below: ['user'] },
    )
  }
  items.push(
    { to: 'devices', label: 'Devices', icon: MonitorIcon },
    { to: 'privacy', label: 'Privacy', icon: ShieldIcon },
    { to: 'profile', label: 'Profile', icon: UserIcon },
  )
  const admin = adminHome(user)
  if (admin) items.push({ to: admin, label: 'Admin', icon: SettingsIcon, below: ADMIN_PAGES })
  return items
}

/**
 * The attribute that marks a link of a section. The router link marks its own page with `aria-current="page"`; a page
 * below it marks the section with `true`. An empty object leaves the link's own mark alone.
 */
export function sectionMark(
  route: string | null,
  own: string,
  below: readonly string[] = [],
): { 'aria-current'?: 'true' } {
  return route !== null && route !== own && below.includes(route) ? { 'aria-current': 'true' } : {}
}
