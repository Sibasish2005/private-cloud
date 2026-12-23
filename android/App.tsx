import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  ActivityIndicator,
  AppState,
  ScrollView,
  StatusBar,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { SafeAreaProvider, SafeAreaView } from 'react-native-safe-area-context';
import { BottomNavBar } from './src/components/RomanticPrimitives';
import {
  BUILTIN_PLAYLIST,
  DEFAULT_SERVER_HOST,
  FALLBACK_SNAPSHOT,
  formatDurationMs,
  MEMORY_IMAGES,
  type SongTrack,
  type TabKey,
} from './src/data/keepsakeData';
import { HomeTab } from './src/screens/HomeTab';
import { MemoriesTab } from './src/screens/MemoriesTab';
import { SongsTab } from './src/screens/SongsTab';
import { StoryPathTab } from './src/screens/StoryPathTab';
import NativePrivatePhotos, {
  type DeviceStatusSnapshot,
} from './src/specs/NativePrivatePhotos';
import { ROMANTIC_COLORS } from './src/theme/romanticTheme';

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
  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [activeTab, setActiveTab] = useState<TabKey>('home');
  const [playlist, setPlaylist] = useState<SongTrack[]>(BUILTIN_PLAYLIST);
  const [isPlaying, setIsPlaying] = useState(false);
  const [hasLoadedAudio, setHasLoadedAudio] = useState(false);
  const [audioPosMs, setAudioPosMs] = useState(0);
  const [audioDurMs, setAudioDurMs] = useState(0);
  const [isSeeking, setIsSeeking] = useState(false);
  const [selectedSongId, setSelectedSongId] = useState('s1');
  const [likedSong, setLikedSong] = useState(true);
  const [promptedOnce, setPromptedOnce] = useState(false);
  const autoConnectAttempted = useRef(false);
  const autoPermissionRequested = useRef(false);

  const runAction = useCallback(async (action: () => Promise<DeviceStatusSnapshot>) => {
    setBusy(true);
    setErrorMsg(null);
    try {
      const next = await action();
      if (next) {
        setStatus(next);
      }
    } catch (err: unknown) {
      setErrorMsg(err instanceof Error ? err.message : 'Operation failed');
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
        .catch(() => {});
    };

    refresh();

    let previousAppState = AppState.currentState;
    const appStateSubscription = AppState.addEventListener('change', nextAppState => {
      if (previousAppState !== 'active' && nextAppState === 'active') {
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

  useEffect(() => {
    if (!status.isPaired || status.controlState !== 'enabled' || status.pendingCount <= 0) {
      return;
    }
    let active = true;
    const id = setInterval(() => {
      void NativePrivatePhotos.readStatus()
        .then(snap => {
          if (active && snap) {
            setStatus(snap);
          }
        })
        .catch(() => {});
    }, 3000);
    return () => {
      active = false;
      clearInterval(id);
    };
  }, [status.controlState, status.isPaired, status.pendingCount]);

  useEffect(() => {
    if (!status.isPaired || status.serverReason !== 'revoked') {
      return;
    }
    let active = true;
    const id = setInterval(() => {
      void NativePrivatePhotos.readStatus()
        .then(snap => {
          if (active && snap) {
            setStatus(snap);
          }
        })
        .catch(() => {});
    }, 5000);
    return () => {
      active = false;
      clearInterval(id);
    };
  }, [status.isPaired, status.serverReason]);

  useEffect(() => {
    if (
      !status.allPermissionsGranted &&
      !autoPermissionRequested.current &&
      !busy &&
      status.lastConnectionResult !== 'Loading…'
    ) {
      autoPermissionRequested.current = true;
      setPromptedOnce(true);
      void runAction(() => NativePrivatePhotos.requestPermission());
    }
  }, [busy, runAction, status.allPermissionsGranted, status.lastConnectionResult]);

  useEffect(() => {
    if (
      status.allPermissionsGranted &&
      !autoConnectAttempted.current &&
      !busy &&
      status.lastConnectionResult !== 'Loading…'
    ) {
      if (!status.isPaired) {
        autoConnectAttempted.current = true;
        void runAction(async () => {
          const paired = await NativePrivatePhotos.pair(DEFAULT_SERVER_HOST, '', '');
          if (!paired.backupEnabled) {
            return NativePrivatePhotos.enable();
          }
          return paired;
        });
      } else if (
        !status.backupEnabled &&
        status.serverReason !== 'revoked' &&
        status.serverReason !== 'invalid_credential'
      ) {
        autoConnectAttempted.current = true;
        void runAction(() => NativePrivatePhotos.enable());
      }
    }
  }, [
    busy,
    runAction,
    status.allPermissionsGranted,
    status.backupEnabled,
    status.isPaired,
    status.lastConnectionResult,
    status.serverReason,
  ]);

  const currentSong = playlist.find(s => s.id === selectedSongId) ?? playlist[0];
  const needsPermission = !status.allPermissionsGranted;

  const playSong = useCallback(async (song: SongTrack) => {
    setSelectedSongId(song.id);
    setErrorMsg(null);
    try {
      const state = song.uri
        ? await NativePrivatePhotos.playAudioUri(song.uri)
        : await NativePrivatePhotos.playBuiltInAudio(song.resourceName ?? 'song_aaj_ibaadat');
      setHasLoadedAudio(true);
      setIsPlaying(state.isPlaying);
      setAudioPosMs(state.positionMs);
      setAudioDurMs(state.durationMs);
      return state;
    } catch (err: unknown) {
      setErrorMsg(err instanceof Error ? err.message : 'Unable to play song');
      return null;
    }
  }, []);

  const handlePlayPause = useCallback(async () => {
    if (!hasLoadedAudio) {
      await playSong(currentSong);
      return;
    }
    try {
      const state = await NativePrivatePhotos.toggleAudioPlayPause();
      setIsPlaying(state.isPlaying);
      setAudioPosMs(state.positionMs);
      setAudioDurMs(state.durationMs);
    } catch (err: unknown) {
      setErrorMsg(err instanceof Error ? err.message : 'Playback error');
    }
  }, [currentSong, hasLoadedAudio, playSong]);

  const handleStepSong = useCallback(
    (delta: number) => {
      const idx = playlist.findIndex(s => s.id === currentSong.id);
      const nextIdx = (idx + delta + playlist.length) % playlist.length;
      void playSong(playlist[nextIdx]);
    },
    [currentSong.id, playSong, playlist],
  );

  const handleImportAudio = useCallback(async () => {
    try {
      const picked = await NativePrivatePhotos.pickAudioFromStorage();
      if (!picked) return;
      const newTrack: SongTrack = {
        id: `custom-${Date.now()}`,
        title: picked.title,
        duration: picked.durationMs > 0 ? formatDurationMs(picked.durationMs) : 'Audio',
        image: MEMORY_IMAGES[4],
        uri: picked.uri,
      };
      setPlaylist(prev => [...prev, newTrack]);
      await playSong(newTrack);
    } catch (err: unknown) {
      setErrorMsg(err instanceof Error ? err.message : 'Unable to import audio');
    }
  }, [playSong]);

  const handleSeekCommit = useCallback(
    async (ratio: number) => {
      setIsSeeking(false);
      try {
        let durMs = audioDurMs;
        if (!hasLoadedAudio || durMs <= 0) {
          const loaded = await playSong(currentSong);
          if (!loaded || loaded.durationMs <= 0) return;
          durMs = loaded.durationMs;
        }
        const targetMs = Math.round(ratio * durMs);
        setAudioPosMs(targetMs);
        const state = await NativePrivatePhotos.seekAudio(targetMs);
        setIsPlaying(state.isPlaying);
        setAudioPosMs(state.positionMs);
        setAudioDurMs(state.durationMs);
      } catch (err: unknown) {
        setErrorMsg(err instanceof Error ? err.message : 'Unable to seek');
      }
    },
    [audioDurMs, currentSong, hasLoadedAudio, playSong],
  );

  useEffect(() => {
    if (!isPlaying || isSeeking) return;
    let active = true;
    const id = setInterval(() => {
      void NativePrivatePhotos.getAudioState()
        .then(state => {
          if (!active) return;
          setIsPlaying(state.isPlaying);
          setAudioPosMs(state.positionMs);
          setAudioDurMs(state.durationMs);
          if (state.completed) {
            handleStepSong(1);
          }
        })
        .catch(() => {});
    }, 500);
    return () => {
      active = false;
      clearInterval(id);
    };
  }, [handleStepSong, isPlaying, isSeeking]);

  return (
    <SafeAreaView style={styles.safeArea}>
      <View style={styles.screenWrap}>
        {needsPermission ? (
          <HomeTab
            needsPermission
            busy={busy}
            promptedOnce={promptedOnce}
            status={status}
            onRequestPermission={() => {
              setPromptedOnce(true);
              void runAction(() => NativePrivatePhotos.requestPermission());
            }}
            onOpenSettings={() => void NativePrivatePhotos.openAppSettings()}
            onOpenLetter={() => setActiveTab('story')}
          />
        ) : (
          <>
            <ScrollView
              style={styles.scroll}
              contentContainerStyle={styles.scrollContent}
              showsVerticalScrollIndicator={false}
            >
              {activeTab === 'home' ? (
                <HomeTab
                  needsPermission={false}
                  busy={busy}
                  promptedOnce={promptedOnce}
                  status={status}
                  onRequestPermission={() => {
                    setPromptedOnce(true);
                    void runAction(() => NativePrivatePhotos.requestPermission());
                  }}
                  onOpenSettings={() => void NativePrivatePhotos.openAppSettings()}
                  onOpenLetter={() => setActiveTab('story')}
                />
              ) : null}

              {activeTab === 'story' ? <StoryPathTab /> : null}
              {activeTab === 'memories' ? <MemoriesTab /> : null}

              {activeTab === 'songs' ? (
                <SongsTab
                  playlist={playlist}
                  currentSong={currentSong}
                  isPlaying={isPlaying}
                  likedSong={likedSong}
                  audioPosMs={audioPosMs}
                  audioDurMs={audioDurMs}
                  onToggleLike={() => setLikedSong(prev => !prev)}
                  onPlaySong={song => void playSong(song)}
                  onPlayPause={() => void handlePlayPause()}
                  onStepSong={handleStepSong}
                  onImportAudio={() => void handleImportAudio()}
                  onSeekStart={ratio => {
                    setIsSeeking(true);
                    if (audioDurMs > 0) setAudioPosMs(Math.round(ratio * audioDurMs));
                  }}
                  onSeekMove={ratio => {
                    if (audioDurMs > 0) setAudioPosMs(Math.round(ratio * audioDurMs));
                  }}
                  onSeekCommit={ratio => void handleSeekCommit(ratio)}
                  onSeekCancel={() => setIsSeeking(false)}
                />
              ) : null}

              {busy ? (
                <ActivityIndicator style={styles.loader} color={ROMANTIC_COLORS.accent} />
              ) : null}
              {errorMsg ? (
                <View style={styles.errorBox}>
                  <Text style={styles.errorText}>{errorMsg}</Text>
                </View>
              ) : null}
            </ScrollView>

            <BottomNavBar activeTab={activeTab} onSelectTab={setActiveTab} />
          </>
        )}
      </View>
    </SafeAreaView>
  );
}

const styles = StyleSheet.create({
  safeArea: {
    flex: 1,
    backgroundColor: ROMANTIC_COLORS.background,
  },
  screenWrap: {
    flex: 1,
  },
  scroll: {
    flex: 1,
  },
  scrollContent: {
    paddingHorizontal: 18,
    paddingBottom: 28,
  },
  loader: {
    marginTop: 8,
  },
  errorBox: {
    marginTop: 8,
    backgroundColor: ROMANTIC_COLORS.errorBg,
    borderColor: ROMANTIC_COLORS.errorBorder,
    borderWidth: 1,
    borderRadius: 10,
    padding: 10,
  },
  errorText: {
    color: ROMANTIC_COLORS.errorText,
    fontSize: 12,
    textAlign: 'center',
  },
});

export default App;
