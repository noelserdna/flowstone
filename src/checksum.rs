/// Detects accidents, not attackers. Every word enters through a reversible operation, so changing any single word
/// always changes the result. `salt` ties the data to its place, so that good data in the wrong place does not pass.
pub fn checksum(salt: u64, data: &[u8]) -> u64 {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let mix = |state: u64, word: u64| (state ^ word).wrapping_mul(K).rotate_left(29);

    let (words, rest) = data.as_chunks::<8>();
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);

    let mut state = mix(salt, data.len() as u64);
    for word in words {
        state = mix(state, u64::from_le_bytes(*word));
    }
    state = mix(state, u64::from_le_bytes(last));
    state = (state ^ (state >> 32)).wrapping_mul(K);
    state ^ (state >> 29)
}
