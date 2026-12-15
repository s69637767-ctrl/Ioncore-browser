//! Deterministic local embedding used to exercise the sqlite-vec hint path
//! before the isolated embedding model from stage 5 exists.

use std::f32::consts::SQRT_2;

pub const EMBEDDING_DIMENSIONS: usize = 384;

fn hash_gram(chars: &[char]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &ch in chars {
        for byte in u32::from(ch).to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

fn accumulate(vector: &mut [f32], gram: &[char]) {
    let hash = hash_gram(gram);
    let bucket = (hash as usize) % vector.len();
    let sign = if hash & (1 << 63) == 0 { 1.0 } else { -1.0 };
    vector[bucket] += sign;
}

pub fn embed(text: &str) -> Vec<f32> {
    let chars: Vec<char> = text
        .to_lowercase()
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .collect();
    let mut vector = vec![0.0f32; EMBEDDING_DIMENSIONS];
    if chars.is_empty() {
        return vector;
    }
    if chars.len() < 3 {
        accumulate(&mut vector, &chars);
    } else {
        for window in chars.windows(3) {
            accumulate(&mut vector, window);
        }
    }
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value /= norm;
        }
    } else {
        // Two identical grams can cancel; fall back to a tiny deterministic
        // direction rather than emitting a zero vector from non-empty text.
        vector[0] = 1.0 / SQRT_2;
        vector[1] = 1.0 / SQRT_2;
    }
    vector
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedding_is_deterministic_normalized_and_layout_sensitive() {
        let first = embed("Rust Browser");
        let second = embed("rust browser");
        assert_eq!(first, second);
        assert_eq!(first.len(), EMBEDDING_DIMENSIONS);
        assert!(first.iter().all(|value| value.is_finite()));
        let norm = first.iter().map(|value| value * value).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4);
        assert!(embed("").iter().all(|value| *value == 0.0));
        assert_ne!(embed("rust"), embed("browser"));
        let empty = embed("   ");
        assert!(empty.iter().all(|value| *value == 0.0));
    }

    #[test]
    fn shared_trigrams_produce_positive_similarity() {
        let query = embed("rust");
        let relevant = embed("Rust language");
        let unrelated = embed("banana");
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        assert!(dot(&query, &relevant) > 0.0);
        assert!(dot(&query, &relevant) > dot(&query, &unrelated));
    }
}
