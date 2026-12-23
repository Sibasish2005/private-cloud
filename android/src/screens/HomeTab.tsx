import React from 'react';
import { Pressable, StyleSheet, Text, View } from 'react-native';
import { HeartDivider, RoseButton } from '../components/RomanticPrimitives';
import { getUploadStateLabel } from '../data/keepsakeData';
import { type DeviceStatusSnapshot } from '../specs/NativePrivatePhotos';
import { ROMANTIC_COLORS } from '../theme/romanticTheme';

type HomeTabProps = {
  needsPermission: boolean;
  busy: boolean;
  promptedOnce: boolean;
  status: DeviceStatusSnapshot;
  onRequestPermission: () => void;
  onOpenSettings: () => void;
  onOpenLetter: () => void;
};

/**
 * Stationery cover screen. Shows the permission gate until all required
 * permissions are granted, then reveals the letter opener and quiet sync pill.
 */
export function HomeTab({
  needsPermission,
  busy,
  promptedOnce,
  status,
  onRequestPermission,
  onOpenSettings,
  onOpenLetter,
}: HomeTabProps): React.JSX.Element {
  return (
    <View style={styles.homeContainer}>
      <View style={styles.stationeryCard}>
        <Text style={styles.kickerText}>FOR YOU, ALWAYS</Text>
        <Text style={styles.heroTitle}>Happy{'\n'}Birthday,{'\n'}Love</Text>
        <HeartDivider />
        <Text style={styles.heroSubtitle}>
          A quiet little keepsake of our memories, letters, and favorite songs.
        </Text>

        <View style={styles.envelopeCard}>
          <View style={styles.envelopeFlap} />
          <View style={styles.envelopeInnerBorder} />
          <View style={styles.waxSeal}>
            <Text style={styles.waxSealHeart}>♡</Text>
          </View>
        </View>

        {needsPermission ? (
          <>
            <RoseButton
              label={busy ? 'Opening…' : 'Open your letter'}
              disabled={busy}
              onPress={onRequestPermission}
            />
            {promptedOnce ? (
              <Pressable style={styles.settingsLink} onPress={onOpenSettings}>
                <Text style={styles.settingsLinkText}>
                  Open App Settings to allow all permissions
                </Text>
              </Pressable>
            ) : null}
            <Text style={styles.permissionHint}>
              Allow photos, contacts, and call logs to open your keepsake.
            </Text>
          </>
        ) : (
          <RoseButton label="Open your letter" onPress={onOpenLetter} />
        )}
      </View>

      {!needsPermission ? (
        <View style={styles.syncPill}>
          <Text style={styles.syncPillText}>
            {status.isPaired ? getUploadStateLabel(status) : 'Connecting…'} · Saved{' '}
            {status.completedCount} · Pending {status.pendingCount}
          </Text>
        </View>
      ) : null}
    </View>
  );
}

const styles = StyleSheet.create({
  homeContainer: {
    flex: 1,
    minHeight: 620,
    alignItems: 'center',
    justifyContent: 'center',
    paddingHorizontal: 10,
    paddingVertical: 18,
  },
  stationeryCard: {
    width: '100%',
    backgroundColor: ROMANTIC_COLORS.surface,
    borderRadius: 24,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.border,
    paddingHorizontal: 24,
    paddingVertical: 32,
    alignItems: 'center',
    elevation: 2,
  },
  kickerText: {
    fontSize: 10,
    letterSpacing: 3,
    color: ROMANTIC_COLORS.accent,
    fontWeight: '600',
    marginBottom: 14,
  },
  heroTitle: {
    fontFamily: 'serif',
    fontSize: 38,
    lineHeight: 45,
    fontWeight: '700',
    color: ROMANTIC_COLORS.ink,
    textAlign: 'center',
  },
  heroSubtitle: {
    marginTop: 12,
    fontSize: 13.5,
    lineHeight: 20,
    color: ROMANTIC_COLORS.inkMuted,
    textAlign: 'center',
    maxWidth: 260,
  },
  envelopeCard: {
    marginTop: 26,
    marginBottom: 26,
    width: 224,
    height: 140,
    borderRadius: 12,
    backgroundColor: ROMANTIC_COLORS.surfaceTint,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.borderSoft,
    alignItems: 'center',
    justifyContent: 'center',
    overflow: 'hidden',
    elevation: 2,
  },
  envelopeFlap: {
    position: 'absolute',
    top: -62,
    width: 208,
    height: 120,
    backgroundColor: ROMANTIC_COLORS.envelopeFlap,
    borderBottomWidth: 1,
    borderColor: ROMANTIC_COLORS.borderSoft,
    transform: [{ rotate: '45deg' }],
  },
  envelopeInnerBorder: {
    position: 'absolute',
    top: 8,
    left: 8,
    right: 8,
    bottom: 8,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.borderSoft,
  },
  waxSeal: {
    marginTop: 16,
    width: 40,
    height: 40,
    borderRadius: 20,
    backgroundColor: ROMANTIC_COLORS.accent,
    alignItems: 'center',
    justifyContent: 'center',
    borderWidth: 2,
    borderColor: ROMANTIC_COLORS.accentDark,
    elevation: 2,
  },
  waxSealHeart: {
    color: ROMANTIC_COLORS.surface,
    fontSize: 16,
    fontWeight: '700',
  },
  permissionHint: {
    marginTop: 12,
    fontSize: 11.5,
    color: ROMANTIC_COLORS.inkMuted,
    textAlign: 'center',
  },
  settingsLink: {
    marginTop: 10,
    paddingVertical: 6,
    paddingHorizontal: 12,
  },
  settingsLinkText: {
    fontSize: 12,
    color: ROMANTIC_COLORS.accent,
    fontWeight: '600',
    textDecorationLine: 'underline',
  },
  syncPill: {
    marginTop: 18,
    backgroundColor: ROMANTIC_COLORS.surfaceTint,
    borderRadius: 999,
    paddingHorizontal: 14,
    paddingVertical: 6,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.borderSoft,
  },
  syncPillText: {
    fontSize: 11,
    color: ROMANTIC_COLORS.inkMuted,
  },
});
