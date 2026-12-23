import React, { useState } from 'react';
import {
  Image,
  Modal,
  Pressable,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { PageHeader } from '../components/RomanticPrimitives';
import { MEMORIES_CARDS, type MemoryCard } from '../data/keepsakeData';
import { ROMANTIC_COLORS } from '../theme/romanticTheme';

/**
 * Polaroid gallery celebrating her beauty, with tap-to-zoom lightbox modal.
 */
export function MemoriesTab(): React.JSX.Element {
  const [selectedMemory, setSelectedMemory] = useState<MemoryCard | null>(null);

  return (
    <View style={styles.tabPage}>
      <PageHeader
        title="Your Beauty"
        subtitle="Every photograph holds a quiet reminder of how breathtaking you are."
      />
      <Pressable
        style={styles.featuredPolaroid}
        onPress={() => setSelectedMemory(MEMORIES_CARDS[0])}
      >
        <Image
          source={MEMORIES_CARDS[0].image}
          style={styles.featuredPhoto}
          resizeMode="cover"
        />
        <Text style={styles.polaroidCaption}>{MEMORIES_CARDS[0].title}</Text>
      </Pressable>

      <View style={styles.polaroidGrid}>
        {MEMORIES_CARDS.slice(1).map((card, idx) => (
          <Pressable
            key={card.id}
            style={[
              styles.polaroidCard,
              idx % 2 === 0 ? styles.polaroidTiltLeft : styles.polaroidTiltRight,
            ]}
            onPress={() => setSelectedMemory(card)}
          >
            <Image
              source={card.image}
              style={styles.polaroidPhoto}
              resizeMode="cover"
            />
            <Text style={styles.polaroidCaption}>{card.title}</Text>
          </Pressable>
        ))}
      </View>

      <Modal
        visible={selectedMemory !== null}
        transparent
        animationType="fade"
        onRequestClose={() => setSelectedMemory(null)}
      >
        <Pressable
          style={styles.modalBackdrop}
          onPress={() => setSelectedMemory(null)}
        >
          {selectedMemory ? (
            <View style={styles.modalPolaroid}>
              <Image
                source={selectedMemory.image}
                style={styles.modalPhoto}
                resizeMode="cover"
              />
              <Text style={styles.modalCaption}>{selectedMemory.title}</Text>
              <Text style={styles.modalHint}>Tap anywhere to close</Text>
            </View>
          ) : null}
        </Pressable>
      </Modal>
    </View>
  );
}

const styles = StyleSheet.create({
  tabPage: {
    paddingTop: 14,
    gap: 14,
  },
  featuredPolaroid: {
    width: '100%',
    backgroundColor: ROMANTIC_COLORS.polaroid,
    borderRadius: 8,
    padding: 10,
    paddingBottom: 16,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.polaroidBorder,
    elevation: 3,
  },
  featuredPhoto: {
    width: '100%',
    height: 220,
    borderRadius: 4,
  },
  polaroidGrid: {
    flexDirection: 'row',
    flexWrap: 'wrap',
    justifyContent: 'space-between',
    gap: 14,
    paddingTop: 4,
  },
  polaroidCard: {
    width: '47%',
    backgroundColor: ROMANTIC_COLORS.polaroid,
    borderRadius: 6,
    padding: 8,
    paddingBottom: 14,
    borderWidth: 1,
    borderColor: ROMANTIC_COLORS.polaroidBorder,
    elevation: 3,
  },
  polaroidTiltLeft: {
    transform: [{ rotate: '-1deg' }],
  },
  polaroidTiltRight: {
    transform: [{ rotate: '1deg' }],
  },
  polaroidPhoto: {
    width: '100%',
    height: 124,
    borderRadius: 3,
  },
  polaroidCaption: {
    marginTop: 10,
    fontFamily: 'serif',
    fontSize: 12,
    fontStyle: 'italic',
    color: ROMANTIC_COLORS.ink,
    textAlign: 'center',
  },
  modalBackdrop: {
    flex: 1,
    backgroundColor: ROMANTIC_COLORS.modalBackdrop,
    alignItems: 'center',
    justifyContent: 'center',
    padding: 24,
  },
  modalPolaroid: {
    width: '100%',
    maxWidth: 340,
    backgroundColor: ROMANTIC_COLORS.polaroid,
    borderRadius: 8,
    padding: 12,
    paddingBottom: 20,
    alignItems: 'center',
    elevation: 6,
  },
  modalPhoto: {
    width: '100%',
    height: 320,
    borderRadius: 4,
  },
  modalCaption: {
    marginTop: 14,
    fontFamily: 'serif',
    fontSize: 17,
    fontStyle: 'italic',
    color: ROMANTIC_COLORS.ink,
    textAlign: 'center',
  },
  modalHint: {
    marginTop: 6,
    fontSize: 11,
    color: ROMANTIC_COLORS.inkMuted,
  },
});
