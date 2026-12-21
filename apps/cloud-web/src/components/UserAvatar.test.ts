import { mount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'
import { avatarSize } from '../format'
import UserAvatar from './UserAvatar.vue'

const ID = '55555555-5555-4555-8555-555555555555'

describe('avatarSize', () => {
  it('takes the smallest stored size that is at least twice the displayed size', () => {
    expect(avatarSize(24)).toBe(64)
    expect(avatarSize(32)).toBe(64)
    expect(avatarSize(33)).toBe(128)
    expect(avatarSize(64)).toBe(128)
    expect(avatarSize(96)).toBe(256)
    expect(avatarSize(128)).toBe(256)
    expect(avatarSize(200)).toBe(512)
    expect(avatarSize(1000)).toBe(512)
  })
})

describe('UserAvatar', () => {
  it('loads the picture lazily at the size that fits, with an empty alt', () => {
    const img = mount(UserAvatar, { props: { name: 'Ada Lovelace', avatar: ID, size: 36 } }).get(
      'img',
    )
    expect(img.attributes('src')).toBe(`/api/v1/pictures/${ID}/128`)
    expect(img.attributes('loading')).toBe('lazy')
    expect(img.attributes('alt')).toBe('')
  })

  it('uses the 256 px picture for a 128 px avatar', () => {
    const wrapper = mount(UserAvatar, { props: { name: 'Ada', avatar: ID, size: 128 } })
    expect(wrapper.get('img').attributes('src')).toBe(`/api/v1/pictures/${ID}/256`)
  })

  it('shows the initials without a picture', () => {
    for (const avatar of [null, undefined]) {
      const wrapper = mount(UserAvatar, { props: { name: 'Ada Lovelace', avatar } })
      expect(wrapper.find('img').exists()).toBe(false)
      expect(wrapper.text()).toBe('AL')
    }
  })

  it('falls back to the initials when the image fails, and tries a new picture again', async () => {
    const wrapper = mount(UserAvatar, { props: { name: 'Ada Lovelace', avatar: ID } })
    await wrapper.get('img').trigger('error')
    expect(wrapper.find('img').exists()).toBe(false)
    expect(wrapper.text()).toBe('AL')
    await wrapper.setProps({ avatar: '66666666-6666-4666-8666-666666666666' })
    expect(wrapper.find('img').exists()).toBe(true)
  })
})
