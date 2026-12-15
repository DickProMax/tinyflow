use super::model::PlaylistOrder;

/// Zero-dependency fair Shuffle-Bag + Sequential scheduler for wallpaper video groups.
/// Guarantees every video in the group plays once before reshuffling and never repeats
/// the exact same video twice in a row when the group contains 2+ videos.
pub struct PlaylistScheduler {
    rng_state: u64,
    played_in_cycle: Vec<String>,
}

impl PlaylistScheduler {
    pub fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        let stack_addr = &nanos as *const u64 as u64;
        let seed = nanos ^ stack_addr.rotate_left(17) ^ 0xA076_1D64_78BD_642F;
        Self::with_seed(seed)
    }

    pub fn with_seed(seed: u64) -> Self {
        Self {
            rng_state: if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed },
            played_in_cycle: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.played_in_cycle.clear();
    }

    fn next_u64(&mut self) -> u64 {
        // xorshift64* (Marsaglia / Vigna) — fast, high statistical quality, zero dependencies.
        let mut x = self.rng_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn pick_next(
        &mut self,
        pool: &[String],
        current: &str,
        order: PlaylistOrder,
    ) -> Option<String> {
        if pool.is_empty() {
            return None;
        }
        if pool.len() == 1 {
            return Some(pool[0].clone());
        }

        match order {
            PlaylistOrder::Sequential => {
                let pos = pool
                    .iter()
                    .position(|x| x.eq_ignore_ascii_case(current));
                match pos {
                    Some(i) => Some(pool[(i + 1) % pool.len()].clone()),
                    None => Some(pool[0].clone()),
                }
            }
            PlaylistOrder::Random => {
                // Keep only history entries still belonging to this pool.
                self.played_in_cycle
                    .retain(|h| pool.iter().any(|p| p.eq_ignore_ascii_case(h)));
                if !current.is_empty()
                    && pool.iter().any(|p| p.eq_ignore_ascii_case(current))
                    && !self
                        .played_in_cycle
                        .iter()
                        .any(|h| h.eq_ignore_ascii_case(current))
                {
                    self.played_in_cycle.push(current.to_string());
                }

                let mut candidates: Vec<&String> = pool
                    .iter()
                    .filter(|p| {
                        !p.eq_ignore_ascii_case(current)
                            && !self
                                .played_in_cycle
                                .iter()
                                .any(|h| h.eq_ignore_ascii_case(p))
                    })
                    .collect();

                if candidates.is_empty() {
                    // Full shuffle cycle finished — start a fresh bag while still avoiding immediate repeat.
                    self.played_in_cycle.clear();
                    if !current.is_empty() && pool.iter().any(|p| p.eq_ignore_ascii_case(current)) {
                        self.played_in_cycle.push(current.to_string());
                    }
                    candidates = pool
                        .iter()
                        .filter(|p| !p.eq_ignore_ascii_case(current))
                        .collect();
                }

                if candidates.is_empty() {
                    return Some(pool[0].clone());
                }
                let idx = (self.next_u64() as usize) % candidates.len();
                let picked = candidates[idx].clone();
                self.played_in_cycle.push(picked.clone());
                Some(picked)
            }
        }
    }
}

