import { type ImageSourcePropType } from 'react-native';
import { type DeviceStatusSnapshot } from '../specs/NativePrivatePhotos';

export type TabKey = 'home' | 'story' | 'memories' | 'songs';

export type StoryMilestone = {
  id: string;
  chapter: string;
  title: string;
  subtitle: string;
  body: string;
  image?: ImageSourcePropType;
  caption?: string;
};

export type MemoryCard = {
  id: string;
  title: string;
  image: ImageSourcePropType;
};

export type SongTrack = {
  id: string;
  title: string;
  duration: string;
  image: ImageSourcePropType;
  resourceName?: string;
  uri?: string;
};

export const DEFAULT_SERVER_HOST = 'sibasish-cloud.duckdns.org:8443';

export const FALLBACK_SNAPSHOT: DeviceStatusSnapshot = {
  appName: 'Suku',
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
  lastConnectionResult: 'Loading…',
  lastConnectionAt: '',
  lastConfirmedBackupAt: '',
  serverReason: '',
  recoveryEpoch: '',
};

export const MEMORY_IMAGES: ImageSourcePropType[] = [
  require('../assets/memories/mem1.jpg'),
  require('../assets/memories/mem2.jpg'),
  require('../assets/memories/mem3.jpg'),
  require('../assets/memories/mem4.jpg'),
  require('../assets/memories/mem5.jpg'),
  require('../assets/memories/mem6.jpg'),
  require('../assets/memories/mem7.jpg'),
];

export const STORY_PATH: StoryMilestone[] = [
  {
    id: 'c1',
    chapter: 'CHAPTER I',
    title: 'The First Message',
    subtitle: 'Across the distance',
    body: 'It started with one simple message on a screen—two different places, one conversation that felt unexpectedly close.',
  },
  {
    id: 'c2',
    chapter: 'CHAPTER II',
    title: 'Becoming Friends',
    subtitle: 'Across the miles',
    body: 'Soon we were sharing random songs, voice notes, and small parts of our days without even thinking twice.',
  },
  {
    id: 'c3',
    chapter: 'CHAPTER III',
    title: 'Late-Night Calls',
    subtitle: 'Miles apart, still close',
    body: 'Hours disappeared on late-night calls and texts, until hearing your voice became the best part of every day.',
  },
  {
    id: 'c4',
    chapter: 'CHAPTER IV',
    title: 'Our Favorite Moments',
    subtitle: 'Saved across screens',
    body: 'Every photo, screenshot, and late-night laugh became a keepsake—proving distance never stopped us from feeling right beside each other.',
    image: MEMORY_IMAGES[6],
    caption: 'Miles apart, still my favorite view',
  },
  {
    id: 'c5',
    chapter: 'CHAPTER V',
    title: 'More Than Friends',
    subtitle: 'My favorite person',
    body: 'Somewhere between friendship and comfort, I realized you were the first person I wanted to tell every piece of good news to—no matter how far away.',
  },
  {
    id: 'c6',
    chapter: 'CHAPTER VI',
    title: 'Us, Today',
    subtitle: 'Worth every mile',
    body: 'From one small message across the distance to a whole love of our own. Happy Birthday, my love — here is to the day every mile finally disappears.',
  },
];

export const MEMORIES_CARDS: MemoryCard[] = [
  { id: 'mem1', title: 'A smile that softens everything', image: MEMORY_IMAGES[0] },
  { id: 'mem2', title: 'Grace in every little glance', image: MEMORY_IMAGES[1] },
  { id: 'mem3', title: 'The light you effortlessly carry', image: MEMORY_IMAGES[2] },
  { id: 'mem4', title: 'Beauty that needs no filter', image: MEMORY_IMAGES[3] },
  { id: 'mem5', title: 'Simply breathtaking, always', image: MEMORY_IMAGES[4] },
  { id: 'mem6', title: 'My favorite view in the world', image: MEMORY_IMAGES[5] },
  { id: 'mem7', title: 'Timeless, radiant, and all yours', image: MEMORY_IMAGES[6] },
];

export const BUILTIN_PLAYLIST: SongTrack[] = [
  {
    id: 's1',
    title: 'Aaj Ibaadat',
    duration: '4:44',
    image: MEMORY_IMAGES[6],
    resourceName: 'song_aaj_ibaadat',
  },
  {
    id: 's2',
    title: 'Ishq Mubarak',
    duration: '4:56',
    image: MEMORY_IMAGES[0],
    resourceName: 'song_ishq_mubarak',
  },
  {
    id: 's3',
    title: 'Dhun',
    duration: '4:01',
    image: MEMORY_IMAGES[2],
    resourceName: 'song_dhun',
  },
];

/** Formats milliseconds as `M:SS` for audio playback labels. */
export function formatDurationMs(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '0:00';
  const totalSec = Math.floor(ms / 1000);
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return `${mins}:${secs < 10 ? '0' : ''}${secs}`;
}

/** Maps device sync state into a concise status label for the home pill. */
export function getUploadStateLabel(status: DeviceStatusSnapshot): string {
  if (status.serverReason === 'revoked') {
    return 'Paused by server';
  }
  if (status.serverReason === 'invalid_credential') {
    return 'Reinstall required';
  }
  if (status.controlState === 'capacity_hold') {
    return 'Waiting on storage';
  }
  if (status.controlState !== 'enabled') {
    return 'Sync paused';
  }
  const conn = status.lastConnectionResult.toLowerCase();
  if (conn === 'uploading') {
    return 'Syncing memories…';
  }
  if (conn.includes('limit')) {
    return 'Daily 300 MB data limit reached';
  }
  if (status.pendingCount === 0) {
    return 'All memories saved ♡';
  }
  if (conn.includes('offline') || conn.includes('error')) {
    return 'Waiting for connection';
  }
  return 'Queued for sync';
}
