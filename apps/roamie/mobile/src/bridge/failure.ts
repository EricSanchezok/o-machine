// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Only public categories reach the screen. Never show thrown text or server bodies.
export function failureCode(error: unknown) {
  const code =
    typeof error === 'string'
      ? error
      : error && typeof error === 'object' && 'code' in error
        ? String(error.code)
        : '';
  return code.toLowerCase().replace(/^err_/, '');
}

export function failureTitle(error: unknown) {
  switch (failureCode(error)) {
    case 'invalid_pairing_ticket':
      return 'badTicket';
    case 'pairing_ticket_expired':
      return 'expiredTicket';
    case 'already_paired':
      return 'alreadyPaired';
    case 'token_revoked':
    case 'missing_credential':
    case 'authentication_expired':
    case 'machine_identity_mismatch':
      return 'expired';
    case 'network_unavailable':
    case 'connection_unavailable':
    case 'timed_out':
    case 'interrupted':
      return 'networkRequired';
    case 'vault_locked':
      return 'locked';
    case 'permission_denied':
      return 'accessDenied';
    case 'permission_required':
      return 'permissionRequired';
    case 'stale_session':
    case 'pairing_removed':
      return 'stale';
    case 'cancellation_unavailable':
      return 'turnUnavailable';
    case 'stale_operation':
      return 'stale';
    case 'pending_deliveries':
      return 'resolvePending';
    case 'notification_relay':
      return 'notificationUntrusted';
    case 'notification_unsupported':
      return 'notificationNoChannel';
    case 'notification_disable_first':
      return 'notificationDisableFirst';
    case 'speech_unavailable':
      return 'speechUnavailable';
    case 'audio_failure':
      return 'voiceError';
    case 'audio_interrupted':
      return 'audioInterrupted';
    case 'audio_output_lost':
      return 'audioOutputLost';
    case 'audio_timeout':
      return 'audioTimeout';
    case 'recording_not_ready':
      return 'recordingNotReady';
    case 'audio_empty':
      return 'audioEmpty';
    case 'invalid_attachment':
      return 'invalidMedia';
    case 'media_too_large':
      return 'mediaTooLarge';
    case 'audio_too_long':
      return 'utteranceLimit';
    case 'audio_limit':
      return 'audioLimit';
    case 'delivery_outcome_unknown':
    case 'outcome_unknown':
      return 'unknownOutcome';
    case 'unavailable':
      return 'unavailable';
    default:
      return 'actionFailed';
  }
}
