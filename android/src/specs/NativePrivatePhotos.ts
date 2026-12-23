import type { CodegenTypes, TurboModule } from 'react-native';
import { TurboModuleRegistry } from 'react-native';

export type DeviceStatusSnapshot = {
  appName: string;
  destinationHost: string;
  isPaired: boolean;
  installationId: string;
  permissionScope: string;
  hasMediaLocation: boolean;
  allPermissionsGranted: boolean;
  controlState: string;
  backupEnabled: boolean;
  pendingCount: CodegenTypes.Int32;
  completedCount: CodegenTypes.Int32;
  blockedCount: CodegenTypes.Int32;
  unsupportedCount: CodegenTypes.Int32;
  lastConnectionResult: string;
  lastConnectionAt: string;
  lastConfirmedBackupAt: string;
  serverReason: string;
  recoveryEpoch: string;
};

export type AudioPlaybackState = {
  isPlaying: boolean;
  positionMs: CodegenTypes.Int32;
  durationMs: CodegenTypes.Int32;
  completed: boolean;
};

export type ImportedAudioTrack = {
  uri: string;
  title: string;
  durationMs: CodegenTypes.Int32;
};

export interface Spec extends TurboModule {
  pair(endpointHost: string, inviteSecret: string, displayName: string): Promise<DeviceStatusSnapshot>;
  requestPermission(): Promise<DeviceStatusSnapshot>;
  reselect(): Promise<DeviceStatusSnapshot>;
  openAppSettings(): Promise<boolean>;
  enable(): Promise<DeviceStatusSnapshot>;
  pause(): Promise<DeviceStatusSnapshot>;
  resume(): Promise<DeviceStatusSnapshot>;
  disable(): Promise<DeviceStatusSnapshot>;
  readStatus(): Promise<DeviceStatusSnapshot>;
  playBuiltInAudio(resourceName: string): Promise<AudioPlaybackState>;
  playAudioUri(uri: string): Promise<AudioPlaybackState>;
  toggleAudioPlayPause(): Promise<AudioPlaybackState>;
  seekAudio(positionMs: CodegenTypes.Int32): Promise<AudioPlaybackState>;
  getAudioState(): Promise<AudioPlaybackState>;
  pickAudioFromStorage(): Promise<ImportedAudioTrack | null>;
  readonly onStatusChanged: CodegenTypes.EventEmitter<DeviceStatusSnapshot>;
}

export default TurboModuleRegistry.getEnforcing<Spec>('NativePrivatePhotos');
