// @vitest-environment node
import { describe, expect, it } from 'vitest'
import {
  counted,
  formatBytes,
  formatDay,
  formatUntil,
  initials,
  publicName,
  triggerLabel,
} from './format'

describe('formatBytes', () => {
  it('uses binary units', () => {
    expect(formatBytes(0)).toBe('0 B')
    expect(formatBytes(1023)).toBe('1023 B')
    expect(formatBytes(1024)).toBe('1 KiB')
    expect(formatBytes(1536)).toBe('1.5 KiB')
    expect(formatBytes(12 * 1024 ** 2)).toBe('12 MiB')
    expect(formatBytes(5 * 1024 ** 3)).toBe('5 GiB')
    expect(formatBytes(4.25 * 1024 ** 3)).toBe('4.3 GiB')
    expect(formatBytes(3 * 1024 ** 4)).toBe('3 TiB')
  })

  it('stays in TiB for huge values and survives bad input', () => {
    expect(formatBytes(2048 * 1024 ** 4)).toBe('2048 TiB')
    expect(formatBytes(-5)).toBe('0 B')
    expect(formatBytes(Number.NaN)).toBe('0 B')
  })
})

describe('triggerLabel', () => {
  it('names the triggers and passes an unknown one through', () => {
    expect(triggerLabel('auto')).toBe('Automatic')
    expect(triggerLabel('pre_restore')).toBe('Before a restore')
    expect(triggerLabel('future')).toBe('future')
  })
})

describe('initials, publicName and formatUntil', () => {
  it('takes the initials of the first two words, or the first two letters of one word', () => {
    expect(initials('Ada Lovelace')).toBe('AL')
    expect(initials('ada')).toBe('AD')
    expect(initials('  a  b  c ')).toBe('AB')
    expect(initials('x')).toBe('X')
    expect(initials('')).toBe('?')
  })

  it('names a user by the display name, else the username', () => {
    expect(publicName({ username: 'ada', display_name: 'Ada L' })).toBe('Ada L')
    expect(publicName({ username: 'ada', display_name: null })).toBe('ada')
    expect(publicName({ username: 'ada', display_name: '  ' })).toBe('ada')
  })

  it('shows the time of day on the same local day, and the date after it', () => {
    const now = new Date(2026, 11, 20, 12, 0)
    expect(formatUntil(new Date(2026, 11, 20, 18, 30).toISOString(), now)).toBe('18:30')
    expect(formatUntil(new Date(2026, 11, 21, 2, 0).toISOString(), now)).toContain('2026')
    expect(formatUntil('nonsense', now)).toBe('nonsense')
  })
})

describe('the words around numbers and dates', () => {
  it('uses the singular for one', () => {
    expect(counted(1, 'session')).toBe('1 session')
    expect(counted(0, 'session')).toBe('0 sessions')
    expect(counted(2, 'snapshot')).toBe('2 snapshots')
  })

  it('writes September with three letters, as the other months', () => {
    expect(formatDay('2026-09-22')).toContain('Sep')
    expect(formatDay('2026-09-22')).not.toContain('Sept')
  })
})
