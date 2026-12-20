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

test('shows pairing setup fields while unpaired and hides them once paired', async () => {
  (mockNative.readStatus as jest.Mock).mockResolvedValueOnce(baseSnapshot);
  let tree!: ReactTestRenderer.ReactTestRenderer;
  await act(async () => {
    tree = ReactTestRenderer.create(<App />);
  });
  const text = JSON.stringify(tree.toJSON());
  expect(text).toContain('Private Photos');
  expect(text).toContain('Pair device');
  expect(text).toContain('Photo access denied');
  expect(text).toContain('Open system Settings');

  (mockNative.readStatus as jest.Mock).mockResolvedValueOnce({
    ...baseSnapshot,
    isPaired: true,
    destinationHost: 'photos.tailnet.ts.net:8443',
    installationId: 'device-uuid-1',
    permissionScope: 'selected',
    hasMediaLocation: true,
    controlState: 'disabled',
    completedCount: 5,
    blockedCount: 2,
    unsupportedCount: 1,
    lastConnectionResult: 'Connected (ok)',
    lastConfirmedBackupAt: '2026-12-04T12:00:00Z',
  });
  await act(async () => {
    tree = ReactTestRenderer.create(<App />);
  });
  const pairedText = JSON.stringify(tree.toJSON());
  expect(pairedText).toContain('https://photos.tailnet.ts.net:8443');
  expect(pairedText).toContain('Selected photos only');
  expect(pairedText).toContain('Reselect photos');
  expect(pairedText).toContain('Enable automatic backup');
  expect(pairedText).toContain('Blocked items: ');
  expect(pairedText).toContain('Unsupported items: ');
  expect(pairedText).not.toContain('Pair device');
});

test('invokes enable and pause commands via native module bridge', async () => {
  (mockNative.readStatus as jest.Mock).mockResolvedValueOnce({
    ...baseSnapshot,
    isPaired: true,
    destinationHost: 'photos.tailnet.ts.net:8443',
    permissionScope: 'full',
    hasMediaLocation: true,
    controlState: 'disabled',
  });
  (mockNative.enable as jest.Mock).mockResolvedValueOnce({
    ...baseSnapshot,
    isPaired: true,
    destinationHost: 'photos.tailnet.ts.net:8443',
    permissionScope: 'full',
    hasMediaLocation: true,
    controlState: 'enabled',
    backupEnabled: true,
  });

  let tree!: ReactTestRenderer.ReactTestRenderer;
  await act(async () => {
    tree = ReactTestRenderer.create(<App />);
  });

  const enableBtn = tree.root.findAll(
    node => node.props?.label === 'Enable automatic backup' && typeof node.props?.onPress === 'function',
  )[0];
  expect(enableBtn).toBeDefined();

  await act(async () => {
    enableBtn!.props.onPress();
  });
  expect(mockNative.enable).toHaveBeenCalledTimes(1);
  expect(JSON.stringify(tree.toJSON())).toContain('Pause');
});

test('explains blocked and unsupported items with recovery guidance', async () => {
  (mockNative.readStatus as jest.Mock).mockResolvedValueOnce({
    ...baseSnapshot,
    isPaired: true,
    destinationHost: 'photos.tailnet.ts.net:8443',
    permissionScope: 'full',
    hasMediaLocation: false,
    controlState: 'enabled',
    backupEnabled: true,
    blockedCount: 3,
    unsupportedCount: 2,
  });

  let tree!: ReactTestRenderer.ReactTestRenderer;
  await act(async () => {
    tree = ReactTestRenderer.create(<App />);
  });
  const text = JSON.stringify(tree.toJSON());
  expect(text).toContain('Open system Settings');
  expect(text).toContain('3 item(s) blocked');
  expect(text).toContain('2 unsupported or oversized file(s)');
});
