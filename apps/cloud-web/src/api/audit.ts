// The action names and target types of the audit log, for the filter lists. They are constants of the protocol crate,
// not part of the bindings: copy them from AUDIT_ACTIONS and AUDIT_TARGET_TYPES in
// gtt-common/crates/protocol/src/audit.rs when that list changes. The server rejects any other value.
export const AUDIT_ACTIONS = [
  'catalog.merge',
  'device.code_reuse',
  'device.pair',
  'device.revoke',
  'device.token_replay',
  'device.update',
  'invite.create',
  'invite.revoke',
  'role.set',
  'save.download',
  'save.unlock',
  'settings.registration_mode',
  'user.bootstrap',
  'user.create',
  'user.delete_cancel',
  'user.delete_request',
  'user.disable',
  'user.enable',
  'user.password_reset',
  'user.purge',
  'user.quota',
  'user.register',
  'user.update',
] as const

export const AUDIT_TARGET_TYPES = ['device', 'game', 'invite', 'user', 'user_game'] as const
