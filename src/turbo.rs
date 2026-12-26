//! Turbo encoder of VARA.
//!
//! Two recursive systematic encoders with feedback 1+D^2+D^3 and output 1+D+D^3 (the 3GPP
//! constituent code, constraint length 4). The second one reads the information bits through the
//! level's information interleaver. Parities are punctured with period Pd: parity 1 at t = 0,
//! parity 2 at t = Pd/2; the systematic bit is always sent. Each encoder is then driven back to
//! state 0 in three steps, sent unpunctured as sys1, p1, sys2, p2 per step.

#[derive(Debug, PartialEq, Eq)]
pub enum TurboError {
    InterleaverLength { expected: usize, got: usize },
    NotAPermutation,
    NotABit { index: usize },
    UnsupportedRate((u8, u8)),
}

/// Tail bits: 3 steps x (sys1, p1, sys2, p2).
pub const TAIL_BITS: usize = 12;
const MEMORY: usize = 3;
const STATES: u8 = 1 << MEMORY;

/// Register bits of a state: r0 is the oldest feedback bit, r2 the newest.
fn register(state: u8) -> (u8, u8, u8) {
    ((state >> 2) & 1, (state >> 1) & 1, state & 1)
}

/// One step of the recursive systematic encoder: (next state, parity bit).
pub fn rsc_step(state: u8, input: u8) -> (u8, u8) {
    let (r0, r1, r2) = register(state);
    let w = input ^ r0 ^ r1;
    let parity = r0 ^ r2 ^ w;
    (((state << 1) | w) & (STATES - 1), parity)
}

/// Input bit that drives the feedback to zero, used to terminate the trellis.
pub fn termination_input(state: u8) -> u8 {
    let (r0, r1, _) = register(state);
    r0 ^ r1
}

pub fn puncture_period(rate: (u8, u8)) -> Option<usize> {
    match rate {
        (1, 3) => Some(1),
        (1, 2) => Some(2),
        (2, 3) => Some(4),
        (3, 4) => Some(6),
        (4, 5) => Some(8),
        (5, 6) => Some(10),
        _ => None,
    }
}

/// Whether information bit i carries parity 1 and parity 2.
fn parities_sent(i: usize, period: usize) -> (bool, bool) {
    let t = i % period;
    (t == 0, t == period / 2)
}

pub fn coded_len(k: usize, rate: (u8, u8)) -> Option<usize> {
    let period = puncture_period(rate)?;
    let parity: usize = (0..k)
        .map(|i| {
            let (a, b) = parities_sent(i, period);
            a as usize + b as usize
        })
        .sum();
    Some(k + parity + TAIL_BITS)
}

/// Parity stream of one encoder plus its termination: (parity, tail inputs, tail parities).
fn encode_one(bits: impl Iterator<Item = u8>) -> (Vec<u8>, [u8; MEMORY], [u8; MEMORY]) {
    let mut state = 0;
    let parity = bits
        .map(|b| {
            let (next, p) = rsc_step(state, b);
            state = next;
            p
        })
        .collect();
    let (mut xs, mut ps) = ([0; MEMORY], [0; MEMORY]);
    for j in 0..MEMORY {
        let x = termination_input(state);
        let (next, p) = rsc_step(state, x);
        (xs[j], ps[j], state) = (x, p, next);
    }
    (parity, xs, ps)
}

pub fn encode(info: &[u8], interleaver: &[u16], rate: (u8, u8)) -> Result<Vec<u8>, TurboError> {
    let k = info.len();
    if interleaver.len() != k {
        return Err(TurboError::InterleaverLength { expected: k, got: interleaver.len() });
    }
    if let Some(index) = info.iter().position(|&b| b > 1) {
        return Err(TurboError::NotABit { index });
    }
    let mut seen = vec![false; k];
    for &i in interleaver {
        match seen.get_mut(i as usize) {
            Some(s) if !*s => *s = true,
            _ => return Err(TurboError::NotAPermutation),
        }
    }
    let period = puncture_period(rate).ok_or(TurboError::UnsupportedRate(rate))?;

    let (p1, x1, q1) = encode_one(info.iter().copied());
    let (p2, x2, q2) = encode_one(interleaver.iter().map(|&i| info[i as usize]));

    let mut out = Vec::with_capacity(coded_len(k, rate).unwrap_or(0));
    for i in 0..k {
        out.push(info[i]);
        let (send1, send2) = parities_sent(i, period);
        if send1 {
            out.push(p1[i]);
        }
        if send2 {
            out.push(p2[i]);
        }
    }
    for j in 0..MEMORY {
        out.extend([x1[j], q1[j], x2[j], q2[j]]);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------------------------

/// Log-likelihood ratios: L = ln P(bit = 0) / P(bit = 1), so a positive value favours 0.
pub type Llr = f64;

/// Extrinsic information is scaled down before it is passed on: the usual correction for the
/// optimism of max-log-MAP (about 0.5 dB better than unscaled at no cost).
const EXTRINSIC_SCALE: f64 = 0.7;

/// What came out of the decoder.
#[derive(Debug, Clone, PartialEq)]
pub struct Decoded {
    pub bits: Vec<u8>,
    /// A-posteriori LLR of every information bit; its magnitude is the decoder's confidence.
    pub llrs: Vec<Llr>,
    /// Iterations run before the hard decisions stopped changing (or the limit).
    pub iterations: usize,
}

/// Received LLRs split back into the streams of `encode`; punctured positions are 0 (no knowledge).
struct Streams {
    sys: Vec<Llr>,
    p1: Vec<Llr>,
    p2: Vec<Llr>,
    /// Termination of each encoder: (systematic, parity) per step.
    tail1: [(Llr, Llr); MEMORY],
    tail2: [(Llr, Llr); MEMORY],
}

fn depuncture(llrs: &[Llr], k: usize, period: usize) -> Streams {
    let mut it = llrs.iter().copied();
    let mut next = || it.next().unwrap_or(0.0);
    let (mut sys, mut p1, mut p2) = (vec![0.0; k], vec![0.0; k], vec![0.0; k]);
    for i in 0..k {
        sys[i] = next();
        let (send1, send2) = parities_sent(i, period);
        if send1 {
            p1[i] = next();
        }
        if send2 {
            p2[i] = next();
        }
    }
    let (mut tail1, mut tail2) = ([(0.0, 0.0); MEMORY], [(0.0, 0.0); MEMORY]);
    for j in 0..MEMORY {
        tail1[j] = (next(), next());
        tail2[j] = (next(), next());
    }
    Streams { sys, p1, p2, tail1, tail2 }
}

/// Max-log-MAP (BCJR) over one terminated constituent code.
///
/// `sys` includes the channel and a-priori information of each information bit; `tail` holds the
/// termination steps. Returns the extrinsic LLR of each information bit.
fn constituent_extrinsic(sys_channel: &[Llr], apriori: &[Llr], parity: &[Llr], tail: &[(Llr, Llr); MEMORY]) -> Vec<Llr> {
    let k = sys_channel.len();
    let steps = k + MEMORY;
    let n = STATES as usize;
    // Branch metric of input u and parity p with LLRs (ls, lp): (+-ls + +-lp) / 2, where a 0 bit
    // counts +, a 1 bit -. Common terms cancel in every comparison below.
    let metric = |ls: Llr, lp: Llr, u: u8, p: u8| {
        let s = if u == 0 { ls } else { -ls };
        let q = if p == 0 { lp } else { -lp };
        0.5 * (s + q)
    };
    let step_inputs = |t: usize| -> (Llr, Llr) {
        if t < k { (sys_channel[t] + apriori[t], parity[t]) } else { tail[t - k] }
    };
    const NEG: f64 = -1e30;

    let mut alpha = vec![vec![NEG; n]; steps + 1];
    alpha[0][0] = 0.0;
    for t in 0..steps {
        let (ls, lp) = step_inputs(t);
        for s in 0..n {
            let a = alpha[t][s];
            if a <= NEG {
                continue;
            }
            for u in 0..2u8 {
                let (next, p) = rsc_step(s as u8, u);
                let m = a + metric(ls, lp, u, p);
                let slot = &mut alpha[t + 1][next as usize];
                if m > *slot {
                    *slot = m;
                }
            }
        }
        // Keep the numbers small; only differences matter.
        let top = alpha[t + 1].iter().copied().fold(NEG, f64::max);
        alpha[t + 1].iter_mut().for_each(|v| *v -= top);
    }

    let mut beta = vec![NEG; n];
    beta[0] = 0.0; // both encoders are driven back to state 0
    let mut ext = vec![0.0; k];
    for t in (0..steps).rev() {
        let (ls, lp) = step_inputs(t);
        let mut best = [NEG; 2];
        let mut prev = vec![NEG; n];
        for s in 0..n {
            for u in 0..2u8 {
                let (next, p) = rsc_step(s as u8, u);
                let b = beta[next as usize];
                if b <= NEG {
                    continue;
                }
                let g = metric(ls, lp, u, p);
                let through = alpha[t][s] + g + b;
                if through > best[u as usize] {
                    best[u as usize] = through;
                }
                if g + b > prev[s] {
                    prev[s] = g + b;
                }
            }
        }
        if t < k {
            // A-posteriori minus what came in for this bit: channel systematic and a-priori.
            ext[t] = (best[0] - best[1]) - sys_channel[t] - apriori[t];
        }
        let top = prev.iter().copied().fold(NEG, f64::max);
        beta = prev.into_iter().map(|v| v - top).collect();
    }
    ext
}

/// Iterative turbo decoding of one frame, the inverse of `encode`.
///
/// `llrs` are the channel LLRs of the coded bits in the order `encode` produced them (missing
/// trailing values count as 0). Decoding stops early once the hard decisions of two successive
/// iterations agree.
pub fn decode(llrs: &[Llr], interleaver: &[u16], rate: (u8, u8), max_iterations: usize) -> Result<Decoded, TurboError> {
    let k = interleaver.len();
    let mut seen = vec![false; k];
    for &i in interleaver {
        match seen.get_mut(i as usize) {
            Some(s) if !*s => *s = true,
            _ => return Err(TurboError::NotAPermutation),
        }
    }
    let period = puncture_period(rate).ok_or(TurboError::UnsupportedRate(rate))?;
    let st = depuncture(llrs, k, period);
    let pi: Vec<usize> = interleaver.iter().map(|&i| i as usize).collect();
    let sys2: Vec<Llr> = pi.iter().map(|&i| st.sys[i]).collect();

    let mut apriori1 = vec![0.0; k];
    let mut posterior = st.sys.clone();
    let mut last_bits: Option<Vec<u8>> = None;
    let mut iterations = 0;
    for it in 1..=max_iterations.max(1) {
        iterations = it;
        let ext1 = constituent_extrinsic(&st.sys, &apriori1, &st.p1, &st.tail1);
        let apriori2: Vec<Llr> = pi.iter().map(|&i| EXTRINSIC_SCALE * ext1[i]).collect();
        let ext2 = constituent_extrinsic(&sys2, &apriori2, &st.p2, &st.tail2);
        // Back to natural order.
        let mut deint = vec![0.0; k];
        for (j, &i) in pi.iter().enumerate() {
            deint[i] = ext2[j];
        }
        for i in 0..k {
            apriori1[i] = EXTRINSIC_SCALE * deint[i];
            posterior[i] = st.sys[i] + ext1[i] + deint[i];
        }
        let bits: Vec<u8> = posterior.iter().map(|&l| (l < 0.0) as u8).collect();
        let stable = last_bits.as_ref() == Some(&bits);
        last_bits = Some(bits);
        if stable {
            break;
        }
    }
    Ok(Decoded { bits: last_bits.unwrap_or_default(), llrs: posterior, iterations })
}
