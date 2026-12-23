import React, { useCallback, useRef } from 'react';
import {
  Image,
  Pressable,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { PageHeader } from '../components/RomanticPrimitives';
import { formatDurationMs, type SongTrack } from '../data/keepsakeData';
import { ROMANTIC_COLORS } from '../theme/romanticTheme';

type SongsTabProps = {
  playlist: SongTrack[];
  currentSong: SongTrack;
  isPlaying: boolean;
  likedSong: boolean;
  audioPosMs: number;
  audioDurMs: number;
  onToggleLike: () => void;
  onPlaySong: (song: SongTrack) => void;
  onPlayPause: () => void;
  onStepSong: (delta: number) => void;
  onImportAudio: () => void;
  onSeekStart: (ratio: number) => void;
  onSeekMove: (ratio: number) => void;
  onSeekCommit: (ratio: number) => void;
  onSeekCancel: () => void;
};

/**
 * Keepsake audio player with interactive seek bar, built-in playlist, and local audio import.
 */
export function SongsTab({
  playlist,
  currentSong,
  isPlaying,
  likedSong,
  audioPosMs,
  audioDurMs,
  onToggleLike,
  onPlaySong,
  onPlayPause,
  onStepSong,
  onImportAudio,
  onSeekStart,
  onSeekMove,
  onSeekCommit,
  onSeekCancel,
}: SongsTabProps): React.JSX.Element {
  const progressRef = useRef<React.ComponentRef<typeof View>>(null);
  const progressMetricsRef = useRef({ pageX: 0, width: 0 });

  const measureProgressBar = useCallback(() => {
    progressRef.current?.measureInWindow((x: number, _y: number, width: number) => {
      if (width > 0) {
        progressMetricsRef.current = { pageX: x, width };
      }
    });
  }, []);

  const computeSeekRatio = useCallback((pageX: number, locationX: number) => {
    const { pageX: barX, width } = progressMetricsRef.current;
    if (width > 0) {
      return Math.max(0, Math.min(1, (pageX - barX) / width));
    }
    return Math.max(0, Math.min(1, locationX / 280));
  }, []);

  const progressPct =
    audioDurMs > 0 ? Math.min(100, Math.max(0, (audioPosMs / audioDurMs) * 100)) : 0;

  return (
    <View style={styles.tabPage}>
      <PageHeader
        title="Songs for You"
        subtitle="A small playlist that always brings me back to us."
      />
      <View style={styles.albumFrame}>
        <Image source={currentSong.image} style={styles.albumArt} resizeMode="cover" />
      </View>

      <View style={styles.songTitleRow}>
        <View style={styles.songMeta}>
          <Text style={styles.songTitle}>{currentSong.title}</Text>
          <Text style={styles.songSubtitle}>
            {isPlaying ? 'Now playing' : 'Tap play to listen'}
          </Text>
        </View>
        <Pressable style={styles.heartButton} onPress={onToggleLike}>
          <Text style={styles.songHeart}>{likedSong ? '♥' : '♡'}</Text>
        </Pressable>
      </View>

      <View
        ref={progressRef}
        style={styles.progressTouchArea}
        onLayout={e => {
          progressMetricsRef.current.width = e.nativeEvent.layout.width;
          measureProgressBar();
        }}
        onStartShouldSetResponder={() => true}
        onMoveShouldSetResponder={() => true}
        onResponderTerminationRequest={() => false}
        onResponderGrant={e => {
          measureProgressBar();
          onSeekStart(computeSeekRatio(e.nativeEvent.pageX, e.nativeEvent.locationX));
        }}
        onResponderMove={e => {
          onSeekMove(computeSeekRatio(e.nativeEvent.pageX, e.nativeEvent.locationX));
        }}
        onResponderRelease={e => {
          onSeekCommit(computeSeekRatio(e.nativeEvent.pageX, e.nativeEvent.locationX));
        }}
        onResponderTerminate={onSeekCancel}
      >
        <View pointerEvents="none" style={styles.progressBarWrap}>
          <View style={styles.progressBarBg}>
            <View style={[styles.progressBarFill, { width: `${progressPct}%` }]} />
          </View>
          <View style={[styles.progressThumb, { left: `${progressPct}%` }]} />
        </View>
      </View>

      <View style={styles.timeRow}>
        <Text style={styles.timeText}>{formatDurationMs(audioPosMs)}</Text>
        <Text style={styles.timeText}>
          {audioDurMs > 0 ? formatDurationMs(audioDurMs) : currentSong.duration}
        </Text>
      </View>

      <View style={styles.controlsRow}>
        <Pressable
          style={styles.controlBtn}
          onPress={() => onStepSong(Math.floor(Math.random() * playlist.length) || 1)}
        >
          <Text style={styles.controlSubtle}>SHUFFLE</Text>
        </Pressable>
        <Pressable style={styles.controlBtn} onPress={() => onStepSong(-1)}>
          <Text style={styles.controlIcon}>‹‹</Text>
        </Pressable>
        <Pressable style={styles.playButton} onPress={onPlayPause}>
          <Text style={styles.playButtonText}>{isPlaying ? '❚❚' : '▶'}</Text>
        </Pressable>
        <Pressable style={styles.controlBtn} onPress={() => onStepSong(1)}>
          <Text style={styles.controlIcon}>››</Text>
        </Pressable>
        <Pressable style={styles.controlBtn} onPress={() => onPlaySong(currentSong)}>
          <Text style={styles.controlSubtle}>REPEAT</Text>
        </Pressable>
      </View>

      <View style={styles.noteBox}>
        <View style={styles.avatarCircle}>
          <Text style={styles.avatarHeart}>♡</Text>
        </View>
        <Text style={styles.noteText}>
          Because you make every ordinary day sound a little softer and brighter. Happy Birthday, my
          love.
        </Text>
      </View>

      <View style={styles.playlistHeader}>
        <Text style={styles.playlistHeading}>Playlist ({playlist.length})</Text>
        <Pressable style={styles.importAudioBtn} onPress={onImportAudio}>
          <Text style={styles.importAudioText}>+ Import audio</Text>
        </Pressable>
      </View>

      {playlist.map(song => {
        const active = song.id === currentSong.id;
        return (
          <Pressable
            key={song.id}
            style={[styles.trackRow, active ? styles.trackRowActive : null]}
            onPress={() => onPlaySong(song)}
          >
            <Image source={song.image} style={styles.trackThumb} resizeMode="cover" />
            <Text style={styles.trackTitle}>{song.title}</Text>
            <Text style={styles.trackDuration}>{song.duration}</Text>
          </Pressable>
        );
      })}
    </View>
  );
}

const styles = StyleSheet.create({
  tabPage: {
    paddingTop: 14,
    gap: 14,
  },
  albumFrame: {
    alignSelf: 'center',
    padding: 6,
    borderRadius: 20,
    backgroundColor: ROMANTIC_COLORS.surface,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.border,
    elevation: 3,
    marginVertical: 2,
  },
  albumArt: {
    width: 196,
    height: 196,
    borderRadius: 15,
  },
  songTitleRow: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    marginTop: 2,
  },
  songMeta: {
    flex: 1,
    paddingRight: 12,
  },
  songTitle: {
    fontFamily: 'serif',
    fontSize: 22,
    fontWeight: '700',
    color: ROMANTIC_COLORS.ink,
  },
  songSubtitle: {
    marginTop: 2,
    fontSize: 12,
    color: ROMANTIC_COLORS.inkMuted,
  },
  heartButton: {
    padding: 6,
  },
  songHeart: {
    fontSize: 22,
    color: ROMANTIC_COLORS.accent,
  },
  progressTouchArea: {
    paddingVertical: 14,
    justifyContent: 'center',
  },
  progressBarWrap: {
    justifyContent: 'center',
  },
  progressBarBg: {
    height: 5,
    borderRadius: 3,
    backgroundColor: ROMANTIC_COLORS.borderSoft,
    overflow: 'hidden',
  },
  progressBarFill: {
    height: '100%',
    backgroundColor: ROMANTIC_COLORS.accent,
  },
  progressThumb: {
    position: 'absolute',
    marginLeft: -8,
    width: 16,
    height: 16,
    borderRadius: 8,
    backgroundColor: ROMANTIC_COLORS.accent,
    borderWidth: 2,
    borderColor: ROMANTIC_COLORS.surface,
    elevation: 2,
  },
  timeRow: {
    flexDirection: 'row',
    justifyContent: 'space-between',
    marginTop: -6,
  },
  timeText: {
    fontSize: 11,
    color: ROMANTIC_COLORS.inkMuted,
    fontVariant: ['tabular-nums'],
  },
  controlsRow: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    paddingHorizontal: 6,
    paddingVertical: 4,
  },
  controlBtn: {
    paddingHorizontal: 8,
    paddingVertical: 8,
  },
  controlSubtle: {
    fontSize: 10,
    letterSpacing: 1,
    fontWeight: '600',
    color: ROMANTIC_COLORS.inkMuted,
  },
  controlIcon: {
    fontSize: 22,
    fontWeight: '600',
    color: ROMANTIC_COLORS.ink,
  },
  playButton: {
    width: 52,
    height: 52,
    borderRadius: 26,
    backgroundColor: ROMANTIC_COLORS.accent,
    alignItems: 'center',
    justifyContent: 'center',
    elevation: 3,
  },
  playButtonText: {
    color: ROMANTIC_COLORS.surface,
    fontSize: 17,
    fontWeight: '700',
  },
  noteBox: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 12,
    backgroundColor: ROMANTIC_COLORS.surfaceTint,
    borderRadius: 14,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.border,
    padding: 13,
  },
  avatarCircle: {
    width: 26,
    height: 26,
    borderRadius: 13,
    backgroundColor: ROMANTIC_COLORS.surfaceTint,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.borderSoft,
    alignItems: 'center',
    justifyContent: 'center',
  },
  avatarHeart: {
    color: ROMANTIC_COLORS.accent,
    fontSize: 11,
  },
  noteText: {
    flex: 1,
    fontFamily: 'serif',
    fontStyle: 'italic',
    fontSize: 12.5,
    lineHeight: 18,
    color: ROMANTIC_COLORS.inkBody,
  },
  playlistHeader: {
    flexDirection: 'row',
    justifyContent: 'space-between',
    alignItems: 'center',
    marginTop: 4,
  },
  playlistHeading: {
    fontFamily: 'serif',
    fontSize: 15,
    fontWeight: '700',
    color: ROMANTIC_COLORS.ink,
  },
  importAudioBtn: {
    backgroundColor: ROMANTIC_COLORS.surface,
    borderColor: ROMANTIC_COLORS.borderSoft,
    borderWidth: 1,
    borderRadius: 999,
    paddingHorizontal: 12,
    paddingVertical: 5,
  },
  importAudioText: {
    fontSize: 11,
    fontWeight: '600',
    color: ROMANTIC_COLORS.accent,
  },
  trackRow: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 10,
    backgroundColor: ROMANTIC_COLORS.surface,
    borderRadius: 12,
    padding: 10,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.border,
  },
  trackRowActive: {
    borderColor: ROMANTIC_COLORS.accent,
    backgroundColor: ROMANTIC_COLORS.surfaceActive,
  },
  trackThumb: {
    width: 38,
    height: 38,
    borderRadius: 8,
  },
  trackTitle: {
    flex: 1,
    fontSize: 13.5,
    fontWeight: '600',
    color: ROMANTIC_COLORS.ink,
  },
  trackDuration: {
    fontSize: 12,
    color: ROMANTIC_COLORS.inkMuted,
    fontVariant: ['tabular-nums'],
  },
});
