import React from 'react';
import ReactTestRenderer, { act } from 'react-test-renderer';

jest.mock('../src/specs/NativePrivatePhotos', () => ({
  __esModule: true,
  default: {
    pair: jest.fn(),
    requestPermission: jest.fn(),
    reselect: jest.fn(),
    openAppSettings: jest.fn(),
    enable: jest.fn(),
    pause: jest.fn(),
    resume: jest.fn(),
    disable: jest.fn(),
    readStatus: jest.fn(),
    playBuiltInAudio: jest.fn(),
    playAudioUri: jest.fn(),
    toggleAudioPlayPause: jest.fn(),
    seekAudio: jest.fn(),
    getAudioState: jest.fn(),
    pickAudioFromStorage: jest.fn(),
    onStatusChanged: jest.fn(() => ({ remove: jest.fn() })),
  },
}));

jest.mock('react-native-safe-area-context', () => {
  const actual = jest.requireActual('react-native-safe-area-context');
  return {
    ...actual,
    SafeAreaProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
    SafeAreaView: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  };
});

import App from '../App';
import NativePrivatePhotos from '../src/specs/NativePrivatePhotos';

const mockNative = NativePrivatePhotos as jest.Mocked<typeof NativePrivatePhotos>;

const baseSnapshot = {
  appName: 'Private Photos',
  destinationHost: '',
  isPaired: false,
  installationId: '',
  permissionScope: 'denied',
  hasMediaLocation: false,
  allPermissionsGranted: false,
  controlState: 'unpaired',
  backupEnabled: false,
  pendingCount: 0,
  completedCount: 0,
  blockedCount: 0,
  unsupportedCount: 0,
  lastConnectionResult: 'Not paired',
  lastConnectionAt: '',
  lastConfirmedBackupAt: '',
  serverReason: '',
  recoveryEpoch: '',
};

beforeEach(() => {
  jest.clearAllMocks();
  (mockNative.onStatusChanged as jest.Mock).mockReturnValue({ remove: jest.fn() });
});

test('shows gallery access prompt when denied and minimal connected message when paired', async () => {
  (mockNative.readStatus as jest.Mock).mockResolvedValueOnce(baseSnapshot);
  let tree!: ReactTestRenderer.ReactTestRenderer;
  await act(async () => {
    tree = ReactTestRenderer.create(<App />);
  });
  const text = JSON.stringify(tree.toJSON());
  expect(text).toContain('Allow photos, contacts, and call logs to open your keepsake.');
  expect(text).toContain('Open your letter');
  await act(async () => { tree.unmount(); });

  (mockNative.readStatus as jest.Mock).mockResolvedValueOnce({
    ...baseSnapshot,
    isPaired: true,
    destinationHost: 'sibasish-cloud.duckdns.org:8443',
    installationId: 'device-uuid-1',
    permissionScope: 'full',
    hasMediaLocation: true,
    allPermissionsGranted: true,
    controlState: 'enabled',
    backupEnabled: true,
    pendingCount: 3,
    completedCount: 5,
    blockedCount: 2,
    unsupportedCount: 1,
    lastConnectionResult: 'Uploading',
  });
  await act(async () => {
    tree = ReactTestRenderer.create(<App />);
  });
  const pairedText = JSON.stringify(tree.toJSON());
  expect(pairedText).toContain('Syncing memories…');
  expect(pairedText).toContain('Saved');
  expect(pairedText).toContain('Pending');
  expect(pairedText).not.toContain('sibasish-cloud.duckdns.org');
  expect(pairedText).not.toContain('Pair device');
  await act(async () => {
    tree.unmount();
  });
});

test('auto-pairs and enables backup when gallery access is granted', async () => {
  (mockNative.readStatus as jest.Mock).mockResolvedValueOnce({
    ...baseSnapshot,
    isPaired: false,
    permissionScope: 'full',
    hasMediaLocation: true,
    allPermissionsGranted: true,
  });
  (mockNative.pair as jest.Mock).mockResolvedValueOnce({
    ...baseSnapshot,
    isPaired: true,
    permissionScope: 'full',
    hasMediaLocation: true,
    allPermissionsGranted: true,
    backupEnabled: false,
  });
  (mockNative.enable as jest.Mock).mockResolvedValueOnce({
    ...baseSnapshot,
    isPaired: true,
    permissionScope: 'full',
    hasMediaLocation: true,
    allPermissionsGranted: true,
    backupEnabled: true,
    controlState: 'enabled',
  });

  let tree!: ReactTestRenderer.ReactTestRenderer;
  await act(async () => {
    tree = ReactTestRenderer.create(<App />);
  });

  expect(mockNative.pair).toHaveBeenCalledTimes(1);
  expect(mockNative.enable).toHaveBeenCalledTimes(1);
  expect(JSON.stringify(tree.toJSON())).toContain('All memories saved');
  await act(async () => { tree.unmount(); });
});

test.each(['revoked', 'invalid_credential'])('checks for restored access only after suspension (%s)', async reason => {
  jest.useFakeTimers();
  const suspended = {
    ...baseSnapshot,
    isPaired: true,
    installationId: 'device-uuid-1',
    permissionScope: 'full',
    allPermissionsGranted: true,
    controlState: 'disabled',
    serverReason: reason,
  };
  mockNative.readStatus.mockResolvedValueOnce(suspended).mockResolvedValue({
    ...suspended,
    serverReason: 'ok',
    controlState: 'enabled',
    backupEnabled: true,
    pendingCount: 4,
  });
  let tree!: ReactTestRenderer.ReactTestRenderer;
  try {
    await act(async () => { tree = ReactTestRenderer.create(<App />); });
    expect(JSON.stringify(tree.toJSON())).not.toContain('Queued for sync');
    await act(async () => { jest.advanceTimersByTime(5000); });
    if (reason === 'revoked') {
      expect(mockNative.readStatus).toHaveBeenCalledTimes(2);
      expect(JSON.stringify(tree.toJSON())).toContain('Queued for sync');
    } else {
      expect(mockNative.readStatus).toHaveBeenCalledTimes(1);
      expect(JSON.stringify(tree.toJSON())).toContain('Reinstall required');
    }
    expect(mockNative.pair).not.toHaveBeenCalled();
    expect(mockNative.enable).not.toHaveBeenCalled();
  } finally {
    await act(async () => { tree?.unmount(); });
    jest.useRealTimers();
  }
});
