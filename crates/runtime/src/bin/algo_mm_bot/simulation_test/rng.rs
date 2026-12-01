//! A small seeded generator. Each domain gets its own stream, so adding draws
//! in one part of the simulation does not shift the draws of another.

pub(super) struct Rng {
    state: u64,
}

impl Rng {
    pub(super) fn new(seed: u64, domain: &str) -> Self {
        let mut rng = Self {
            state: seed ^ fnv1a(domain),
        };
        // Spread nearby seeds apart before the first draw.
        for _ in 0..4 {
            rng.next_u64();
        }
        rng
    }

    /// splitmix64.
    pub(super) fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in [0, 1).
    pub(super) fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// An integer in [low, high].
    pub(super) fn int(&mut self, low: u64, high: u64) -> u64 {
        assert!(low <= high);
        low + self.next_u64() % (high - low + 1)
    }

    /// A number in [low, high).
    pub(super) fn float(&mut self, low: f64, high: f64) -> f64 {
        low + self.unit() * (high - low)
    }

    /// `true` with probability `p`.
    pub(super) fn bool(&mut self, p: f64) -> bool {
        self.unit() < p
    }

    pub(super) fn pick<T: Clone>(&mut self, values: &[T]) -> T {
        values[self.next_u64() as usize % values.len()].clone()
    }

    /// A standard normal draw (Box-Muller).
    pub(super) fn normal(&mut self) -> f64 {
        let u1 = self.unit().max(f64::MIN_POSITIVE);
        let u2 = self.unit();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }
}

fn fnv1a(text: &str) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01B3);
    }
    hash
}
