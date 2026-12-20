import React, { useCallback, useEffect, useState } from 'react';
import {
  ActivityIndicator,
  AppState,
  Pressable,
  ScrollView,
  StatusBar,
  StyleSheet,
  Text,
  TextInput,
  View,
} from 'react-native';
import { SafeAreaProvider, SafeAreaView } from 'react-native-safe-area-context';
import NativePrivatePhotos, {
  type DeviceStatusSnapshot,
} from './src/specs/NativePrivatePhotos';

const FALLBACK_SNAPSHOT: DeviceStatusSnapshot = {
  appName: 'Private Photos',
  destinationHost: '',
  isPaired: false,
  installationId: '',
  permissionScope: 'denied',
  hasMediaLocation: false,
  controlState: 'unpaired',
  backupEnabled: false,
  pendingCount: 0,
  completedCount: 0,
  blockedCount: 0,
  unsupportedCount: 0,
  lastConnectionResult: 'Loading…',
  lastConnectionAt: '',
  lastConfirmedBackupAt: '',
  serverReason: '',
  recoveryEpoch: '',
};

function formatScopeLabel(scope: string): string {
  switch (scope) {
    case 'full':
      return 'Full photo access';
    case 'selected':
      return 'Selected photos only';
    default:
      return 'Photo access denied';
  }
}

function formatControlLabel(controlState: string): string {
  switch (controlState) {
    case 'enabled':
      return 'Active (once-a-day silent sync)';
    case 'paused':
      return 'Paused';
    case 'disabled':
      return 'Disabled (ready to enable)';
    case 'permission_blocked':
      return 'Blocked — restore photo permission';
    case 'capacity_hold':
      return 'Waiting on server capacity';
    default:
      return 'Not paired';
  }
}

function App(): React.JSX.Element {
  return (
    <SafeAreaProvider>
      <StatusBar barStyle="dark-content" />
      <MainScreen />
    </SafeAreaProvider>
  );
}

function MainScreen(): React.JSX.Element {
  const [status, setStatus] = useState<DeviceStatusSnapshot>(FALLBACK_SNAPSHOT);
  const [hostInput, setHostInput] = useState('');
  const [inviteInput, setInviteInput] = useState('');
  const [nameInput, setNameInput] = useState('My Android Phone');
  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const runAction = useCallback(async (action: () => Promise<DeviceStatusSnapshot>) => {
    setBusy(true);
    setErrorMsg(null);
    try {
      const next = await action();
      setStatus(next);
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : 'Operation failed';
      setErrorMsg(msg);
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => {
    let mounted = true;
    const refresh = () => {
      void NativePrivatePhotos.readStatus()
        .then(snap => {
          if (mounted) {
            setStatus(snap);
          }
        })
        .catch(err => {
          if (mounted) {
            setErrorMsg(err instanceof Error ? err.message : 'Unable to read device status');
          }
        });
    };
    refresh();

    let previousAppState = AppState.currentState;
    const appStateSubscription = AppState.addEventListener('change', nextAppState => {
      if (nextAppState === 'active' && previousAppState === 'background') {
        refresh();
      }
      previousAppState = nextAppState;
    });

    const subscription = NativePrivatePhotos.onStatusChanged(next => {
      if (mounted) {
        setStatus(next);
      }
    });

    return () => {
      mounted = false;
      appStateSubscription.remove();
      subscription.remove();
    };
  }, []);

  const handlePair = () => {
    void runAction(async () => {
      const snap = await NativePrivatePhotos.pair(hostInput, inviteInput, nameInput);
      setInviteInput('');
      return snap;
    });
  };

  return (
    <SafeAreaView style={styles.safeArea}>
      <ScrollView contentContainerStyle={styles.container}>
        <Text style={styles.title}>{status.appName || 'Private Photos'}</Text>
        <Text style={styles.subtitle}>
          Copies authorized shared images only to your private tailnet server. Your originals stay untouched on this phone.
        </Text>

        {errorMsg ? (
          <View style={styles.errorBox}>
            <Text style={styles.errorText}>{errorMsg}</Text>
          </View>
        ) : null}

        <View style={styles.card}>
          <Text style={styles.sectionLabel}>Destination</Text>
          <Text style={styles.valueText}>
            {status.isPaired ? `https://${status.destinationHost}` : 'Not paired'}
          </Text>
          <Text style={styles.metaText}>
            Status: {formatControlLabel(status.controlState)}
          </Text>
          <Text style={styles.metaText}>
            Runs silently once a day on unmetered Wi-Fi with zero upload notifications.
          </Text>
        </View>

        {!status.isPaired ? (
          <View style={styles.card}>
            <Text style={styles.sectionLabel}>One-time pairing</Text>
            <Text style={styles.metaText}>
              Enter your server hostname (without https://). Leave the invitation code blank if open enrollment is enabled.
            </Text>
            <TextInput
              style={styles.input}
              placeholder="photos.example.org:8443"
              autoCapitalize="none"
              autoCorrect={false}
              value={hostInput}
              onChangeText={setHostInput}
            />
            <TextInput
              style={styles.input}
              placeholder="Invitation code (optional)"
              autoCapitalize="none"
              autoCorrect={false}
              secureTextEntry
              value={inviteInput}
              onChangeText={setInviteInput}
            />
            <TextInput
              style={styles.input}
              placeholder="Device name"
              value={nameInput}
              onChangeText={setNameInput}
            />
            <ActionButton
              label="Pair device"
              disabled={busy || !hostInput.trim()}
              onPress={handlePair}
            />
          </View>
        ) : null}

        <View style={styles.card}>
          <Text style={styles.sectionLabel}>Media access scope</Text>
          <Text style={styles.valueText}>{formatScopeLabel(status.permissionScope)}</Text>
          <Text style={styles.metaText}>
            {status.hasMediaLocation
              ? 'Original location EXIF preservation: Allowed'
              : 'Original EXIF location permission missing — grant media location in Settings so originals are not redacted.'}
          </Text>
          {status.permissionScope === 'selected' ? (
            <Text style={styles.warnText}>
              Partial access active: only selected photos are visible. Use Reselect photos or grant full access so future photos sync without re-asking.
            </Text>
          ) : null}
          {status.permissionScope === 'denied' ? (
            <Text style={styles.warnText}>
              Photo permission is currently denied. Grant full image access for autonomous daily backup.
            </Text>
          ) : null}

          <View style={styles.row}>
            <ActionButton
              label="Grant / select images"
              disabled={busy}
              onPress={() => void runAction(() => NativePrivatePhotos.requestPermission())}
            />
            {status.permissionScope === 'selected' ? (
              <ActionButton
                label="Reselect photos"
                secondary
                disabled={busy}
                onPress={() => void runAction(() => NativePrivatePhotos.reselect())}
              />
            ) : null}
          </View>
          {status.permissionScope === 'denied' || !status.hasMediaLocation ? (
            <ActionButton
              label="Open system Settings"
              secondary
              disabled={busy}
              onPress={() => void NativePrivatePhotos.openAppSettings()}
            />
          ) : null}
        </View>

        <View style={styles.card}>
          <Text style={styles.sectionLabel}>Backup controls</Text>
          {status.isPaired ? (
            <View style={styles.row}>
              {status.controlState === 'disabled' ? (
                <ActionButton
                  label="Enable automatic backup"
                  disabled={busy || status.permissionScope === 'denied'}
                  onPress={() => void runAction(() => NativePrivatePhotos.enable())}
                />
              ) : null}
              {status.controlState === 'enabled' || status.controlState === 'capacity_hold' ? (
                <ActionButton
                  label="Pause"
                  secondary
                  disabled={busy}
                  onPress={() => void runAction(() => NativePrivatePhotos.pause())}
                />
              ) : null}
              {status.controlState === 'paused' ? (
                <ActionButton
                  label="Resume"
                  disabled={busy || status.permissionScope === 'denied'}
                  onPress={() => void runAction(() => NativePrivatePhotos.resume())}
                />
              ) : null}
              {status.controlState !== 'disabled' && status.controlState !== 'unpaired' ? (
                <ActionButton
                  label="Disable"
                  secondary
                  disabled={busy}
                  onPress={() => void runAction(() => NativePrivatePhotos.disable())}
                />
              ) : null}
            </View>
          ) : (
            <Text style={styles.metaText}>Pair this phone first before enabling backup.</Text>
          )}
        </View>

        <View style={styles.card}>
          <Text style={styles.sectionLabel}>Progress & connection</Text>
          <Text style={styles.metaText}>
            Last connection: {status.lastConnectionResult || 'None'}
            {status.lastConnectionAt ? ` (${status.lastConnectionAt})` : ''}
          </Text>
          {status.backupEnabled && status.lastConnectionResult === 'Offline / unreachable' ? (
            <Text style={styles.warnText}>
              Check Wi-Fi and Tailscale. The app will retry when it can reach your private server.
            </Text>
          ) : null}
          <Text style={styles.metaText}>Eligible pending: {status.pendingCount}</Text>
          {status.backupEnabled && status.pendingCount > 0 ? (
            <Text style={styles.metaText}>
              Pending photos stay queued. Backup resumes when Android allows it and the private server is available.
            </Text>
          ) : null}
          <Text style={styles.metaText}>Completed backups: {status.completedCount}</Text>
          <Text style={styles.metaText}>Blocked items: {status.blockedCount}</Text>
          <Text style={styles.metaText}>Unsupported items: {status.unsupportedCount}</Text>
          {status.blockedCount > 0 ? (
            <Text style={styles.warnText}>
              {`${status.blockedCount} item(s) blocked from unredacted backup. Grant full photo access and media location in system Settings so exact originals can copy.`}
            </Text>
          ) : null}
          {status.unsupportedCount > 0 ? (
            <Text style={styles.metaText}>
              {`${status.unsupportedCount} unsupported or oversized file(s) remain only on this phone (supported: JPEG, PNG, still WebP).`}
            </Text>
          ) : null}
          <Text style={styles.metaText}>
            Last confirmed server backup: {status.lastConfirmedBackupAt || 'None yet'}
          </Text>
          <ActionButton
            label="Refresh status"
            secondary
            disabled={busy}
            onPress={() => void runAction(() => NativePrivatePhotos.readStatus())}
          />
        </View>

        {busy ? <ActivityIndicator size="small" style={styles.spinner} /> : null}
      </ScrollView>
    </SafeAreaView>
  );
}

type ActionButtonProps = {
  label: string;
  onPress: () => void;
  disabled?: boolean;
  secondary?: boolean;
};

function ActionButton({
  label,
  onPress,
  disabled = false,
  secondary = false,
}: ActionButtonProps): React.JSX.Element {
  return (
    <Pressable
      onPress={onPress}
      disabled={disabled}
      style={[
        styles.button,
        secondary ? styles.buttonSecondary : styles.buttonPrimary,
        disabled ? styles.buttonDisabled : null,
      ]}>
      <Text style={secondary ? styles.buttonTextSecondary : styles.buttonTextPrimary}>
        {label}
      </Text>
    </Pressable>
  );
}

const styles = StyleSheet.create({
  safeArea: {
    flex: 1,
    backgroundColor: '#f5f7f9',
  },
  container: {
    padding: 16,
    gap: 12,
  },
  title: {
    fontSize: 26,
    fontWeight: '700',
    color: '#111827',
  },
  subtitle: {
    fontSize: 14,
    color: '#4b5563',
  },
  card: {
    backgroundColor: '#ffffff',
    borderRadius: 10,
    padding: 14,
    borderWidth: 1,
    borderColor: '#e5e7eb',
    gap: 8,
  },
  sectionLabel: {
    fontSize: 13,
    fontWeight: '700',
    textTransform: 'uppercase',
    color: '#374151',
  },
  valueText: {
    fontSize: 16,
    fontWeight: '600',
    color: '#111827',
  },
  metaText: {
    fontSize: 13,
    color: '#4b5563',
  },
  warnText: {
    fontSize: 13,
    color: '#92400e',
    backgroundColor: '#fef3c7',
    padding: 8,
    borderRadius: 6,
  },
  errorBox: {
    backgroundColor: '#fee2e2',
    padding: 10,
    borderRadius: 8,
  },
  errorText: {
    color: '#991b1b',
    fontSize: 13,
  },
  input: {
    borderWidth: 1,
    borderColor: '#d1d5db',
    borderRadius: 8,
    paddingHorizontal: 10,
    paddingVertical: 8,
    fontSize: 14,
    color: '#111827',
  },
  row: {
    flexDirection: 'row',
    flexWrap: 'wrap',
    gap: 8,
  },
  button: {
    paddingHorizontal: 14,
    paddingVertical: 10,
    borderRadius: 8,
    alignSelf: 'flex-start',
  },
  buttonPrimary: {
    backgroundColor: '#1f2937',
  },
  buttonSecondary: {
    backgroundColor: '#e5e7eb',
  },
  buttonDisabled: {
    opacity: 0.45,
  },
  buttonTextPrimary: {
    color: '#ffffff',
    fontWeight: '600',
    fontSize: 14,
  },
  buttonTextSecondary: {
    color: '#111827',
    fontWeight: '600',
    fontSize: 14,
  },
  spinner: {
    marginTop: 8,
  },
});

export default App;
