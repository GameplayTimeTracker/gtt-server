import { describe, expect, it } from 'vitest'
import { formatBytes, triggerLabel } from './format'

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
