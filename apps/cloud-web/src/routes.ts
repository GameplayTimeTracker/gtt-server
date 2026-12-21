import { defineRoutes, type TypedRouterLink } from '@gtt/ui/router'
import FeedPage from './pages/FeedPage.vue'
import DevicesPage from './pages/DevicesPage.vue'
import GamePage from './pages/GamePage.vue'
import GamesPage from './pages/GamesPage.vue'
import ChangePasswordPage from './pages/ChangePasswordPage.vue'
import InvitePage from './pages/InvitePage.vue'
import LoginPage from './pages/LoginPage.vue'
import NotFoundPage from './pages/NotFoundPage.vue'
import OAuthAuthorizePage from './pages/OAuthAuthorizePage.vue'
import PrivacyPage from './pages/PrivacyPage.vue'
import ProfilePage from './pages/ProfilePage.vue'
import RankingsPage from './pages/RankingsPage.vue'
import RegisterPage from './pages/RegisterPage.vue'
import SavePage from './pages/SavePage.vue'
import SavesPage from './pages/SavesPage.vue'
import SessionsPage from './pages/SessionsPage.vue'
import SetupPage from './pages/SetupPage.vue'
import StatsPage from './pages/StatsPage.vue'
import TrashPage from './pages/TrashPage.vue'
import UserPage from './pages/UserPage.vue'

export const routes = defineRoutes({
  // The guard always redirects `/` to the games or to the login, so this page never shows.
  home: { path: '/', component: NotFoundPage },
  setup: { path: '/setup', component: SetupPage },
  login: { path: '/login', component: LoginPage },
  register: { path: '/register', component: RegisterPage },
  invite: { path: '/invite', component: InvitePage },
  changePassword: { path: '/change-password', component: ChangePasswordPage },
  games: { path: '/games', component: GamesPage },
  game: { path: '/games/:id', component: GamePage },
  saves: { path: '/saves', component: SavesPage },
  // A static segment beats a param, so `/saves/trash` is never a game.
  savesTrash: { path: '/saves/trash', component: TrashPage },
  save: { path: '/saves/:userGameId', component: SavePage },
  sessions: { path: '/sessions', component: SessionsPage },
  stats: { path: '/stats', component: StatsPage },
  devices: { path: '/devices', component: DevicesPage },
  // The consent page of desktop pairing. It decides itself where a visitor who is not logged in goes (ADR 0043).
  oauthAuthorize: { path: '/oauth/authorize', component: OAuthAuthorizePage },
  profile: { path: '/profile', component: ProfilePage },
  privacy: { path: '/privacy', component: PrivacyPage },
  feed: { path: '/feed', component: FeedPage },
  // The public profile of a user (ADR 0078); `/profile` is the caller's own account.
  user: { path: '/users/:id', component: UserPage },
  rankings: { path: '/rankings', component: RankingsPage },
  adminUsers: { path: '/admin/users', component: () => import('./pages/admin/AdminUsersPage.vue') },
  adminInvites: {
    path: '/admin/invites',
    component: () => import('./pages/admin/AdminInvitesPage.vue'),
  },
  adminStorage: {
    path: '/admin/storage',
    component: () => import('./pages/admin/AdminStoragePage.vue'),
  },
  adminUserSaves: {
    path: '/admin/users/:id/saves',
    component: () => import('./pages/admin/AdminUserSavesPage.vue'),
  },
  adminSettings: {
    path: '/admin/settings',
    component: () => import('./pages/admin/AdminSettingsPage.vue'),
  },
  adminSgdb: { path: '/admin/sgdb', component: () => import('./pages/admin/AdminSgdbPage.vue') },
  adminCatalog: {
    path: '/admin/catalog',
    component: () => import('./pages/admin/AdminCatalogPage.vue'),
  },
  adminAudit: { path: '/admin/audit', component: () => import('./pages/admin/AdminAuditPage.vue') },
  notFound: { path: '/not-found', component: NotFoundPage },
})

/** The text for the browser tab, and so for a screen reader after each navigation. */
export const PAGE_TITLES: Record<keyof typeof routes, string> = {
  home: 'GTT Cloud',
  setup: 'Set up the server',
  login: 'Sign in',
  register: 'Create an account',
  invite: 'Accept an invite',
  changePassword: 'Choose a new password',
  games: 'Games',
  game: 'Game',
  saves: 'Saves',
  savesTrash: 'Trash',
  save: 'Saves of a game',
  sessions: 'Sessions',
  stats: 'Stats',
  devices: 'Devices',
  oauthAuthorize: 'Connect a device',
  profile: 'Profile',
  privacy: 'Privacy',
  feed: 'Now playing',
  user: 'Player',
  rankings: 'Rankings',
  adminUsers: 'Users',
  adminInvites: 'Invites',
  adminStorage: 'Storage',
  adminUserSaves: 'Saves of a user',
  adminSettings: 'Registration',
  adminSgdb: 'SGDB',
  adminCatalog: 'Catalog',
  adminAudit: 'Audit log',
  notFound: 'Page not found',
}

// Types the `<RouterLink to>` of every template against this route table.
declare module 'vue' {
  interface GlobalComponents {
    RouterLink: TypedRouterLink<typeof routes>
  }
}
