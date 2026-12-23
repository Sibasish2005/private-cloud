import React from 'react';
import { Pressable, StyleSheet, Text, View } from 'react-native';
import { type TabKey } from '../data/keepsakeData';
import { ROMANTIC_COLORS } from '../theme/romanticTheme';

/** Delicate hairline divider with a centered heart accent. */
export function HeartDivider(): React.JSX.Element {
  return (
    <View style={styles.dividerRow}>
      <View style={styles.dividerLine} />
      <Text style={styles.dividerHeart}>♡</Text>
      <View style={styles.dividerLine} />
    </View>
  );
}

/** Shared editorial header for each inner keepsake tab. */
export function PageHeader({
  title,
  subtitle,
}: {
  title: string;
  subtitle: string;
}): React.JSX.Element {
  return (
    <View style={styles.pageHeader}>
      <Text style={styles.pageTitle}>{title}</Text>
      <HeartDivider />
      <Text style={styles.pageSubtitle}>{subtitle}</Text>
    </View>
  );
}

/** Primary rose-pink pill action button. */
export function RoseButton({
  label,
  onPress,
  disabled = false,
}: {
  label: string;
  onPress: () => void;
  disabled?: boolean;
}): React.JSX.Element {
  return (
    <Pressable
      accessibilityRole="button"
      disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => [
        styles.roseButton,
        disabled ? styles.roseButtonDisabled : null,
        pressed && !disabled ? styles.roseButtonPressed : null,
      ]}
    >
      <Text style={styles.roseButtonText}>{label}</Text>
    </Pressable>
  );
}

const TABS: ReadonlyArray<{ key: TabKey; label: string }> = [
  { key: 'home', label: 'Home' },
  { key: 'story', label: 'Story' },
  { key: 'memories', label: 'Memories' },
  { key: 'songs', label: 'Songs' },
];

/** Minimalist bottom navigation bar with active rose indicator dot. */
export function BottomNavBar({
  activeTab,
  onSelectTab,
}: {
  activeTab: TabKey;
  onSelectTab: (tab: TabKey) => void;
}): React.JSX.Element {
  return (
    <View style={styles.bottomBar}>
      {TABS.map(tab => {
        const active = activeTab === tab.key;
        return (
          <Pressable
            key={tab.key}
            style={styles.tabBtn}
            onPress={() => onSelectTab(tab.key)}
          >
            <Text style={[styles.tabLabel, active ? styles.tabActive : null]}>
              {tab.label}
            </Text>
            <View style={[styles.tabDot, active ? styles.tabDotActive : null]} />
          </Pressable>
        );
      })}
    </View>
  );
}

const styles = StyleSheet.create({
  dividerRow: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 10,
    marginTop: 14,
    width: 150,
    alignSelf: 'center',
  },
  dividerLine: {
    flex: 1,
    height: 1,
    backgroundColor: ROMANTIC_COLORS.borderSoft,
  },
  dividerHeart: {
    color: ROMANTIC_COLORS.accent,
    fontSize: 13,
  },
  pageHeader: {
    alignItems: 'center',
    marginBottom: 4,
  },
  pageTitle: {
    fontFamily: 'serif',
    fontSize: 28,
    fontWeight: '700',
    color: ROMANTIC_COLORS.ink,
  },
  pageSubtitle: {
    marginTop: 8,
    fontSize: 12.5,
    color: ROMANTIC_COLORS.inkMuted,
    textAlign: 'center',
  },
  roseButton: {
    backgroundColor: ROMANTIC_COLORS.accent,
    paddingHorizontal: 32,
    paddingVertical: 14,
    borderRadius: 999,
    elevation: 2,
  },
  roseButtonDisabled: {
    opacity: 0.6,
  },
  roseButtonPressed: {
    opacity: 0.88,
  },
  roseButtonText: {
    color: ROMANTIC_COLORS.surface,
    fontSize: 15,
    fontWeight: '600',
    letterSpacing: 0.3,
  },
  bottomBar: {
    flexDirection: 'row',
    borderTopWidth: 1,
    borderColor: ROMANTIC_COLORS.border,
    backgroundColor: ROMANTIC_COLORS.surface,
    paddingTop: 10,
    paddingBottom: 8,
  },
  tabBtn: {
    flex: 1,
    alignItems: 'center',
    gap: 4,
  },
  tabLabel: {
    fontSize: 12,
    color: ROMANTIC_COLORS.inkMuted,
    fontWeight: '500',
    letterSpacing: 0.2,
  },
  tabActive: {
    color: ROMANTIC_COLORS.accent,
    fontWeight: '700',
  },
  tabDot: {
    width: 4,
    height: 4,
    borderRadius: 2,
    backgroundColor: 'transparent',
  },
  tabDotActive: {
    backgroundColor: ROMANTIC_COLORS.accent,
  },
});
