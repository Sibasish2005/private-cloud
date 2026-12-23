import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  Animated,
  Easing,
  Image,
  Pressable,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { PageHeader } from '../components/RomanticPrimitives';
import { STORY_PATH } from '../data/keepsakeData';
import { ROMANTIC_COLORS } from '../theme/romanticTheme';

/**
 * Interactive animated long-distance journey timeline from first message to today.
 */
export function StoryPathTab(): React.JSX.Element {
  const [activeIndex, setActiveIndex] = useState(0);
  const anims = useRef(STORY_PATH.map(() => new Animated.Value(0))).current;
  const pulse = useRef(new Animated.Value(1)).current;

  const runEntrance = useCallback(() => {
    anims.forEach(a => a.setValue(0));
    Animated.stagger(
      110,
      anims.map(a =>
        Animated.timing(a, {
          toValue: 1,
          duration: 420,
          easing: Easing.out(Easing.cubic),
          useNativeDriver: true,
        }),
      ),
    ).start();
  }, [anims]);

  useEffect(() => {
    runEntrance();
    const loop = Animated.loop(
      Animated.sequence([
        Animated.timing(pulse, {
          toValue: 1.24,
          duration: 950,
          easing: Easing.inOut(Easing.ease),
          useNativeDriver: true,
        }),
        Animated.timing(pulse, {
          toValue: 1,
          duration: 950,
          easing: Easing.inOut(Easing.ease),
          useNativeDriver: true,
        }),
      ]),
    );
    loop.start();
    return () => loop.stop();
  }, [pulse, runEntrance]);

  const progressPct = ((activeIndex + 1) / STORY_PATH.length) * 100;

  return (
    <View style={styles.tabPage}>
      <PageHeader
        title="Our Path"
        subtitle="From a single message across the miles to everything we are."
      />

      <View style={styles.journeyCard}>
        <View style={styles.journeyTopRow}>
          <Text style={styles.journeyLabel}>
            {STORY_PATH[activeIndex].chapter} · {STORY_PATH[activeIndex].title}
          </Text>
          <Text style={styles.journeyCount}>
            {activeIndex + 1} / {STORY_PATH.length}
          </Text>
        </View>
        <View style={styles.journeyTrack}>
          <View style={[styles.journeyFill, { width: `${progressPct}%` }]} />
        </View>
        <View style={styles.pathControlsRow}>
          <Pressable
            style={styles.pathActionBtn}
            onPress={() => {
              setActiveIndex(0);
              runEntrance();
            }}
          >
            <Text style={styles.pathActionText}>Replay path</Text>
          </Pressable>
          <Pressable
            style={styles.pathNextBtn}
            onPress={() => setActiveIndex(prev => (prev + 1) % STORY_PATH.length)}
          >
            <Text style={styles.pathNextText}>
              {activeIndex === STORY_PATH.length - 1 ? 'Start over' : 'Next step ›'}
            </Text>
          </Pressable>
        </View>
      </View>

      <View style={styles.pathList}>
        {STORY_PATH.map((step, idx) => {
          const isCurrent = idx === activeIndex;
          const isReached = idx <= activeIndex;
          const isLast = idx === STORY_PATH.length - 1;
          const opacity = anims[idx];
          const translateY = anims[idx].interpolate({
            inputRange: [0, 1],
            outputRange: [14, 0],
          });

          return (
            <Animated.View
              key={step.id}
              style={[styles.pathRow, { opacity, transform: [{ translateY }] }]}
            >
              <View style={styles.pathRail}>
                <View style={styles.pathNodeWrap}>
                  {isCurrent ? (
                    <Animated.View
                      style={[
                        styles.pathNodeHalo,
                        { transform: [{ scale: pulse }] },
                      ]}
                    />
                  ) : null}
                  <View
                    style={[
                      styles.pathNode,
                      isReached ? styles.pathNodeActive : null,
                    ]}
                  />
                </View>
                {!isLast ? (
                  <View
                    style={[
                      styles.pathLine,
                      idx < activeIndex ? styles.pathLineActive : null,
                    ]}
                  />
                ) : null}
              </View>

              <Pressable
                style={[
                  styles.pathCard,
                  isCurrent ? styles.pathCardActive : null,
                ]}
                onPress={() => setActiveIndex(idx)}
              >
                <View style={styles.pathCardHeader}>
                  <Text style={styles.pathChapter}>{step.chapter}</Text>
                  <Text style={styles.pathSubtitle}>{step.subtitle}</Text>
                </View>
                <Text style={styles.pathTitle}>{step.title}</Text>
                <Text style={styles.pathBody}>{step.body}</Text>
                {step.image ? (
                  <View style={styles.pathPhotoWrap}>
                    <Image
                      source={step.image}
                      style={styles.pathPhotoImg}
                      resizeMode="cover"
                    />
                    {step.caption ? (
                      <Text style={styles.photoCaption}>{step.caption}</Text>
                    ) : null}
                  </View>
                ) : null}
              </Pressable>
            </Animated.View>
          );
        })}
      </View>
    </View>
  );
}

const styles = StyleSheet.create({
  tabPage: {
    paddingTop: 14,
    gap: 14,
  },
  journeyCard: {
    marginTop: 6,
    backgroundColor: ROMANTIC_COLORS.surface,
    borderRadius: 16,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.border,
    padding: 14,
    gap: 8,
  },
  journeyTopRow: {
    flexDirection: 'row',
    justifyContent: 'space-between',
    alignItems: 'center',
  },
  journeyLabel: {
    fontFamily: 'serif',
    fontSize: 13,
    fontWeight: '600',
    color: ROMANTIC_COLORS.ink,
  },
  journeyTrack: {
    height: 5,
    borderRadius: 3,
    backgroundColor: ROMANTIC_COLORS.borderSoft,
    overflow: 'hidden',
  },
  journeyFill: {
    height: '100%',
    backgroundColor: ROMANTIC_COLORS.accent,
  },
  journeyCount: {
    fontSize: 11,
    color: ROMANTIC_COLORS.inkMuted,
  },
  pathControlsRow: {
    flexDirection: 'row',
    justifyContent: 'space-between',
    alignItems: 'center',
    marginTop: 2,
  },
  pathActionBtn: {
    paddingVertical: 4,
    paddingHorizontal: 2,
  },
  pathActionText: {
    fontSize: 11.5,
    color: ROMANTIC_COLORS.inkMuted,
    fontWeight: '600',
  },
  pathNextBtn: {
    backgroundColor: ROMANTIC_COLORS.surfaceActive,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.borderSoft,
    borderRadius: 999,
    paddingHorizontal: 12,
    paddingVertical: 5,
  },
  pathNextText: {
    fontSize: 11.5,
    color: ROMANTIC_COLORS.accent,
    fontWeight: '700',
  },
  pathList: {
    paddingTop: 4,
  },
  pathRow: {
    flexDirection: 'row',
    alignItems: 'stretch',
    gap: 12,
  },
  pathRail: {
    width: 22,
    alignItems: 'center',
  },
  pathNodeWrap: {
    width: 22,
    height: 22,
    alignItems: 'center',
    justifyContent: 'center',
    marginTop: 14,
  },
  pathNodeHalo: {
    position: 'absolute',
    width: 18,
    height: 18,
    borderRadius: 9,
    backgroundColor: ROMANTIC_COLORS.accentHalo,
  },
  pathNode: {
    width: 10,
    height: 10,
    borderRadius: 5,
    backgroundColor: ROMANTIC_COLORS.borderSoft,
    borderWidth: 2,
    borderColor: ROMANTIC_COLORS.background,
  },
  pathNodeActive: {
    backgroundColor: ROMANTIC_COLORS.accent,
  },
  pathLine: {
    flex: 1,
    width: 2,
    backgroundColor: ROMANTIC_COLORS.border,
    marginVertical: 2,
  },
  pathLineActive: {
    backgroundColor: ROMANTIC_COLORS.accentSoft,
  },
  pathCard: {
    flex: 1,
    backgroundColor: ROMANTIC_COLORS.surface,
    borderRadius: 16,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.border,
    padding: 14,
    marginBottom: 14,
    gap: 5,
  },
  pathCardActive: {
    borderColor: ROMANTIC_COLORS.accent,
    backgroundColor: ROMANTIC_COLORS.surfaceActive,
    elevation: 2,
  },
  pathCardHeader: {
    flexDirection: 'row',
    justifyContent: 'space-between',
    alignItems: 'center',
  },
  pathChapter: {
    fontSize: 10,
    letterSpacing: 1.8,
    fontWeight: '700',
    color: ROMANTIC_COLORS.accent,
  },
  pathSubtitle: {
    fontSize: 11,
    fontStyle: 'italic',
    color: ROMANTIC_COLORS.inkMuted,
  },
  pathTitle: {
    fontFamily: 'serif',
    fontSize: 17,
    fontWeight: '700',
    color: ROMANTIC_COLORS.ink,
  },
  pathBody: {
    fontSize: 13,
    lineHeight: 19,
    color: ROMANTIC_COLORS.inkBody,
  },
  pathPhotoWrap: {
    marginTop: 8,
    backgroundColor: ROMANTIC_COLORS.polaroid,
    padding: 6,
    paddingBottom: 10,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.border,
  },
  pathPhotoImg: {
    width: '100%',
    height: 135,
    borderRadius: 4,
  },
  photoCaption: {
    marginTop: 7,
    fontFamily: 'serif',
    fontSize: 11,
    fontStyle: 'italic',
    color: ROMANTIC_COLORS.inkMuted,
    textAlign: 'center',
  },
});
