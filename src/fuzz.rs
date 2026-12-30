//! Made-up input for the parsers that read what others wrote: it grows out of
//! good input by cuts, copies and strange bytes. Each run takes the same path,
//! so a failure comes back. `KINETTY_FUZZ=100000` takes that many steps, and
//! `KINETTY_FUZZ_SEED=7` another path.

/// Numbers that look random and are the same in each run.
pub struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number from 0 up to but not `end`.
    pub fn below(&mut self, end: usize) -> usize {
        (self.next() % end.max(1) as u64) as usize
    }

    pub fn pick<'a, T: ?Sized>(&mut self, from: &[&'a T]) -> &'a T {
        from[self.below(from.len())]
    }

    /// So many of `from` in a row, at most.
    pub fn text(&mut self, from: &[&str], most: usize) -> String {
        (0..self.below(most + 1)).map(|_| self.pick(from)).collect()
    }

    /// The input in pieces, as a slow link would bring it.
    pub fn pieces<'a>(&mut self, mut input: &'a [u8]) -> Vec<&'a [u8]> {
        let mut pieces = Vec::new();
        while !input.is_empty() {
            let (piece, rest) = input.split_at(1 + self.below(input.len().min(9)));
            pieces.push(piece);
            input = rest;
        }
        pieces
    }

    /// Change `input` in a few places, with bytes and `words`.
    fn change(&mut self, input: &mut Vec<u8>, words: &[&[u8]]) {
        for _ in 0..1 + self.below(6) {
            let at = self.below(input.len() + 1);
            let to = at + self.below((input.len() - at).min(12) + 1);
            match self.below(5) {
                0 => drop(input.drain(at..to)),
                1 => {
                    let copy = input[at..to].to_vec();
                    let there = self.below(input.len() + 1);
                    input.splice(there..there, copy);
                }
                2 if at < input.len() => input[at] = self.next() as u8,
                3 => input.truncate(at.max(input.len() / 2)),
                _ => {
                    let word = self.pick(words);
                    input.splice(at..to, word.iter().copied());
                }
            }
        }
    }
}

/// Says what the input was when a check fails.
struct Shown<'a>(usize, &'a [u8]);

impl Drop for Shown<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("step {}: \"{}\"", self.0, self.1.escape_ascii());
        }
    }
}

/// Check so many made-up inputs. They grow out of `seeds`, with `words` that
/// mean something to the parser.
pub fn grown(steps: usize, seeds: &[&[u8]], words: &[&[u8]], mut check: impl FnMut(&[u8], &mut Dice)) {
    let given = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<usize>().ok());
    let mut dice = Dice(given("KINETTY_FUZZ_SEED").unwrap_or(1) as u64);
    for step in 0..given("KINETTY_FUZZ").unwrap_or(steps) {
        let mut input = dice.pick(seeds).to_vec();
        if step >= seeds.len() {
            dice.change(&mut input, words);
        }
        let shown = Shown(step, &input);
        check(&input, &mut dice);
        drop(shown);
    }
}

/// The same for parsers of text.
pub fn written(steps: usize, seeds: &[&str], words: &[&str], mut check: impl FnMut(&str, &mut Dice)) {
    let seeds: Vec<&[u8]> = seeds.iter().map(|s| s.as_bytes()).collect();
    let words: Vec<&[u8]> = words.iter().map(|s| s.as_bytes()).collect();
    grown(steps, &seeds, &words, |input, dice| {
        check(&String::from_utf8_lossy(input), dice)
    });
}
