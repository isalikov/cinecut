//! Checked speech: which words hold up when one source range is recognised several times.
//!
//! `agree` lines up the words of all passes and counts votes. It never picks a word: where the
//! passes differ, the slot is unconfirmed and lists every reading.
//!
//! **Pieces.** Words are cut into the pieces `transcript::tokens` compares, so "что-то" and
//! "что то" are the same two pieces. A word without letters or digits is not speech and is
//! ignored. Shown text drops the punctuation around a word.
//!
//! **Alignment.** Passes are put in an order that depends only on their content, then added one
//! by one to a table (columns are slots) and realigned until nothing moves. Order is always
//! kept. Equal pieces attract each other, less so the further apart they are in time, and short
//! words tolerate less drift than long ones, since a short word is more likely to be said twice.
//! Different pieces share a slot when they were heard at about the same time.
//!
//! **Joins.** Two neighbouring slots become one in two cases:
//! - The passes split the same letters differently ("не бегать", "небегать"). The slot holds
//!   both readings as rivals: they sound alike but can mean different things, so this is not
//!   counted as agreement.
//! - At least half of the passes that heard both pieces wrote them as one word ("что-то"), and
//!   the votes on both pieces are the same. The word is then shown whole; no vote changes.
//!
//! Slots stay apart if joining them would make passes agree that did not agree in each slot.
//!
//! **Range.** Voting comes before clipping: a slot belongs to the range when its middle does,
//! wherever the times of single passes fall.
//!
//! **Silence and inventions.** A pass without words in the range has no vote, unless words were
//! dropped from it as inventions. Then it speaks against every slot: a model that invents where
//! another pass hears a phrase is evidence that there is no clear speech.

use crate::time::{FLICKS, Time};
use crate::transcript::{Word, tokens};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::BTreeMap;

/// Bumped when the passes, the alignment or the voting rule change (part of cache keys).
pub const HEARING_VERSION: u32 = 1;

/// A word needs at least this many passes.
const MIN_AGREED: usize = 3;
/// Passes that may differ (another word, or none) without making a word unconfirmed.
const MAX_DISSENT: usize = 1;

/// One recognition of the range: a treatment of the sound and a width of context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pass {
    pub name: String,
    /// Words in source time; wide passes also hear words outside the range.
    pub words: Vec<Word>,
    /// Words removed from this pass as inventions of the model or sound labels.
    #[serde(default)]
    pub dropped: usize,
}

/// One reading of a slot and how many passes gave it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Variant {
    /// Empty: passes that count as heard but have no word here.
    pub text: String,
    pub passes: usize,
}

/// One place in the speech where at least one pass heard a word.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    pub start: Time,
    pub end: Time,
    /// The word enough passes agree on; `None` means unknown, and nothing is chosen.
    pub confirmed: Option<String>,
    /// Passes behind the most common word. When most passes heard nothing here this is still
    /// the count of the word, so a word only one pass heard has `agreed` 1.
    pub agreed: usize,
    /// Passes with a vote: those that recognised any words in the range, and those whose words
    /// were all dropped as inventions.
    pub heard: usize,
    /// Every reading, most common first. The counts add up to `heard`.
    pub variants: Vec<Variant>,
}

/// The checked speech of one source range. Agreement is evidence, not proof: the passes share
/// one model and can share an error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hearing {
    pub version: u32,
    pub model: String,
    pub from: Time,
    pub to: Time,
    pub passes: Vec<Pass>,
    pub slots: Vec<Slot>,
}

/// Align the words of all passes and vote on each slot inside `[from, to)`. The result does not
/// depend on the order of the passes.
pub fn agree(passes: &[Pass], from: Time, to: Time) -> Vec<Slot> {
    let mut table = Table::new(passes);
    table.align();
    let columns = table.join(
        table
            .columns
            .iter()
            .map(|c| Cells::from_column(c))
            .collect(),
    );
    let times = table.times(&columns);
    let kept: Vec<(&Cells, (Time, Time))> = columns
        .iter()
        .zip(times)
        .filter(|(_, (start, end))| {
            let middle = midpoint(*start, *end);
            middle >= from && middle < to
        })
        .collect();
    let heard: Vec<usize> = (0..table.passes.len())
        .filter(|&p| table.dropped[p] > 0 || kept.iter().any(|(c, _)| !c.0[p].is_empty()))
        .collect();
    kept.iter()
        .map(|(cells, (start, end))| table.vote(cells, &heard, *start, *end))
        .collect()
}

/// The part of a word that is compared as a unit: one token of `transcript::tokens`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Piece {
    /// Compared form: lower case, ё as е.
    key: String,
    start: Time,
    end: Time,
    /// Index of the word in its pass, and the bytes of `text` this piece covers.
    word: usize,
    span: (usize, usize),
    text: String,
}

/// The pieces of one word. Its time is shared out by letters.
fn pieces(index: usize, word: &Word) -> Vec<Piece> {
    let text = &word.text;
    let mut out: Vec<Piece> = Vec::new();
    let mut at = 0;
    for raw in text.split_inclusive(|c: char| !(c.is_alphanumeric() || c == '\'')) {
        let begin = at;
        at += raw.len();
        let key = tokens(raw).concat().replace('ё', "е");
        if key.is_empty() {
            continue;
        }
        let outer = |c: char| !c.is_alphanumeric();
        let lead = raw.len() - raw.trim_start_matches(outer).len();
        let span = (begin + lead, begin + raw.trim_end_matches(outer).len());
        out.push(Piece {
            key,
            start: word.start,
            end: word.end.max(word.start),
            word: index,
            span,
            text: text.clone(),
        });
    }
    if out.len() > 1 {
        let total: usize = out.iter().map(|p| p.key.chars().count()).sum();
        let (start, length) = (
            word.start.0 as i128,
            word.end.0.max(word.start.0) as i128 - word.start.0 as i128,
        );
        let mut before = 0;
        for piece in &mut out {
            let time = |letters: usize| {
                Time((start + length * letters as i128 / total.max(1) as i128) as i64)
            };
            piece.start = time(before);
            before += piece.key.chars().count();
            piece.end = time(before);
        }
    }
    out
}

/// What each pass heard in one slot: a run of its pieces, empty when it heard nothing.
#[derive(Debug, Clone)]
struct Cells(Vec<std::ops::Range<usize>>);

impl Cells {
    fn from_column(column: &[Option<usize>]) -> Cells {
        Cells(
            column
                .iter()
                .map(|cell| cell.map_or(0..0, |i| i..i + 1))
                .collect(),
        )
    }

    /// This slot and the next one as a single slot. Order is kept within a pass and no piece is
    /// skipped, so the two runs are always consecutive.
    fn followed_by(&self, next: &Cells) -> Cells {
        let join = |(a, b): (&std::ops::Range<usize>, &std::ops::Range<usize>)| {
            if a.is_empty() {
                b.clone()
            } else if b.is_empty() {
                a.clone()
            } else {
                a.start..b.end
            }
        };
        Cells(self.0.iter().zip(&next.0).map(join).collect())
    }
}

/// Score of an unpaired word against each pass that does not have it. Two words share a slot
/// when that scores better than leaving both unpaired (twice this).
const UNPAIRED: i64 = -250;
/// Score of the same word at the same time.
const SAME: i64 = 1000;
/// Best score of two different words: nearly the same spelling at the same time.
const SIMILAR: i64 = 300;
/// Lowest score of a pair, so one stray time cannot outweigh all other passes.
const WORST: i64 = -2000;
/// Realignment rounds; in practice one or two are enough.
const ROUNDS: usize = 8;

/// How well two pieces of different passes fit one slot.
fn fit(a: &Piece, b: &Piece) -> i64 {
    // The model often stretches one side of a word over a pause, so the closer side counts.
    let apart = a.start.0.abs_diff(b.start.0).min(a.end.0.abs_diff(b.end.0));
    let ms = i64::try_from(apart / (FLICKS as u64 / 1000)).unwrap_or(i64::MAX);
    if ms >= SIMILAR - WORST {
        return WORST;
    }
    let score = if a.key == b.key {
        // Drift at which the same word stops being taken for the same moment.
        let reach = (500 + 100 * a.key.chars().count() as i64).min(1500);
        SAME - ms * (SAME - 2 * UNPAIRED) / reach
    } else if -ms <= 2 * UNPAIRED - SIMILAR {
        // Too far apart to share a slot whatever the spelling.
        -ms
    } else {
        likeness(&a.key, &b.key) - ms
    };
    score.max(WORST)
}

/// 0 (nothing in common) to `SIMILAR`, by edit distance.
fn likeness(a: &str, b: &str) -> i64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let change = diagonal + usize::from(x != y);
            diagonal = row[j + 1];
            row[j + 1] = change.min(diagonal + 1).min(row[j] + 1);
        }
    }
    let longest = a.len().max(b.len()).max(1);
    SIMILAR * (longest - row[b.len()].min(longest)) as i64 / longest as i64
}

fn midpoint(a: Time, b: Time) -> Time {
    Time((a.0 as i128 + b.0 as i128).div_euclid(2) as i64)
}

/// Median; the middle of the two central values for an even count.
fn median(mut times: Vec<Time>) -> Time {
    times.sort();
    match times.len() {
        0 => Time::ZERO,
        n => midpoint(times[(n - 1) / 2], times[n / 2]),
    }
}

/// A slot being built: for each pass, the index of its piece.
type Column = Vec<Option<usize>>;

struct Table {
    /// Pieces of the passes that heard anything, in an order that depends only on content.
    passes: Vec<Vec<Piece>>,
    /// Words dropped from each of these passes.
    dropped: Vec<usize>,
    /// Passes left without any word after inventions were dropped.
    only_inventions: usize,
    columns: Vec<Column>,
}

impl Table {
    fn new(passes: &[Pass]) -> Table {
        let (mut spoken, empty): (Vec<_>, Vec<_>) = passes
            .iter()
            .map(|pass| {
                let words = pass.words.iter().enumerate();
                let pieces: Vec<Piece> = words.flat_map(|(i, w)| pieces(i, w)).collect();
                (pieces, pass.dropped)
            })
            .partition(|(pieces, _)| !pieces.is_empty());
        // Passes that compare equal are identical, so the input order leaves no trace.
        spoken.sort();
        let (passes, dropped) = spoken.into_iter().unzip();
        Table {
            passes,
            dropped,
            only_inventions: empty.iter().filter(|(_, dropped)| *dropped > 0).count(),
            columns: Vec::new(),
        }
    }

    /// Fill `columns`: start from the pass most like the others, add the rest, then take each
    /// pass out and put it back against all others until nothing changes.
    fn align(&mut self) {
        let count = self.passes.len();
        let mut likeness = vec![0i64; count];
        for a in 0..count {
            for b in a + 1..count {
                let (_, score) = self.insert(b, &self.insert(a, &[], 0).0, 1);
                likeness[a] += score;
                likeness[b] += score;
            }
        }
        let mut order: Vec<usize> = (0..count).collect();
        order.sort_by_key(|&p| (Reverse(likeness[p]), p));
        for (placed, &p) in order.iter().enumerate() {
            self.columns = self.insert(p, &self.columns, placed).0;
        }
        for _ in 0..ROUNDS {
            let before = self.columns.clone();
            for &p in &order {
                let mut rest = std::mem::take(&mut self.columns);
                for column in &mut rest {
                    column[p] = None;
                }
                rest.retain(|column| column.iter().any(Option::is_some));
                self.columns = self.insert(p, &rest, count - 1).0;
            }
            if self.columns == before {
                break;
            }
        }
    }

    /// The best alignment of pass `p` with `columns`, which hold `placed` other passes, and its
    /// score.
    fn insert(&self, p: usize, columns: &[Column], placed: usize) -> (Vec<Column>, i64) {
        let pieces = &self.passes[p];
        let alone = UNPAIRED * placed as i64;
        let held: Vec<Vec<&Piece>> = columns
            .iter()
            .map(|column| {
                let cells = column.iter().zip(&self.passes);
                cells
                    .filter_map(|(cell, pass)| cell.map(|i| &pass[i]))
                    .collect()
            })
            .collect();
        let width = pieces.len() + 1;
        // best[c * width + i]: the first c columns against the first i pieces. The second number
        // is minus the shared slots: on equal scores words stay apart.
        let mut best = vec![(0i64, 0i64); (columns.len() + 1) * width];
        let mut step = vec![Step::Share; best.len()];
        for c in 0..=columns.len() {
            for i in 0..width {
                let mut top: Option<((i64, i64), Step)> = None;
                let mut offer = |(before, shared): (i64, i64), change: i64, kind: Step| {
                    let score = (before + change, shared - i64::from(kind == Step::Share));
                    if top.is_none_or(|(s, _)| score > s) {
                        top = Some((score, kind));
                    }
                };
                if c > 0 && i > 0 {
                    let others = &held[c - 1];
                    let missing = UNPAIRED * placed.saturating_sub(others.len()) as i64;
                    let fits: i64 = others.iter().map(|o| fit(&pieces[i - 1], o)).sum();
                    offer(best[(c - 1) * width + i - 1], fits + missing, Step::Share);
                }
                if c > 0 {
                    let skipped = UNPAIRED * held[c - 1].len() as i64;
                    offer(best[(c - 1) * width + i], skipped, Step::Skip);
                }
                if i > 0 {
                    offer(best[c * width + i - 1], alone, Step::Alone);
                }
                if let Some((score, kind)) = top {
                    best[c * width + i] = score;
                    step[c * width + i] = kind;
                }
            }
        }
        let (mut c, mut i) = (columns.len(), pieces.len());
        let mut out = Vec::with_capacity(c.max(i));
        while c > 0 || i > 0 {
            let kind = step[c * width + i];
            let mut column = match kind {
                Step::Alone => vec![None; self.passes.len()],
                Step::Share | Step::Skip => {
                    c -= 1;
                    columns[c].clone()
                }
            };
            if kind != Step::Skip {
                i -= 1;
                column[p] = Some(i);
            }
            out.push(column);
        }
        out.reverse();
        (self.by_time(out), best.last().map_or(0, |b| b.0))
    }

    /// Put slots in order of time where the passes leave it open: the alignment only fixes the
    /// order of slots that some pass has in common.
    fn by_time(&self, columns: Vec<Column>) -> Vec<Column> {
        let start = |column: &Column| {
            let cells = column.iter().zip(&self.passes);
            median(
                cells
                    .filter_map(|(c, pass)| c.map(|i| pass[i].start))
                    .collect(),
            )
        };
        // Slots of each pass, first one last.
        let mut queues: Vec<Vec<usize>> = vec![Vec::new(); self.passes.len()];
        for (c, column) in columns.iter().enumerate().rev() {
            for (queue, _) in queues.iter_mut().zip(column).filter(|(_, x)| x.is_some()) {
                queue.push(c);
            }
        }
        let starts: Vec<Time> = columns.iter().map(start).collect();
        let mut out = Vec::with_capacity(columns.len());
        loop {
            // A slot is ready when it is the next one of every pass that has it.
            let ready = |c: usize| {
                let mut cells = columns[c].iter().zip(&queues);
                cells.all(|(cell, queue)| cell.is_none() || queue.last() == Some(&c))
            };
            let next = queues.iter().filter_map(|q| q.last().copied());
            let Some(c) = next.filter(|&c| ready(c)).min_by_key(|&c| (starts[c], c)) else {
                return out;
            };
            for queue in &mut queues {
                if queue.last() == Some(&c) {
                    queue.pop();
                }
            }
            out.push(columns[c].clone());
        }
    }

    /// Compared form of what pass `p` heard in a slot, pieces separated by spaces.
    fn key(&self, cells: &Cells, p: usize) -> String {
        let heard = &self.passes[p][cells.0[p].clone()];
        let keys: Vec<&str> = heard.iter().map(|x| x.key.as_str()).collect();
        keys.join(" ")
    }

    /// The same as written by the pass, without the punctuation around words.
    fn spelling(&self, cells: &Cells, p: usize) -> String {
        let heard = &self.passes[p][cells.0[p].clone()];
        let words: Vec<&str> = heard
            .chunk_by(|a, b| a.word == b.word)
            .filter_map(|w| {
                let (first, last) = (w.first()?, w.last()?);
                first.text.get(first.span.0..last.span.1)
            })
            .collect();
        words.join(" ")
    }

    /// Put together neighbouring slots that hold one word (see "Joins" in the module docs).
    fn join(&self, columns: Vec<Cells>) -> Vec<Cells> {
        let mut apart: Vec<Cells> = Vec::new();
        let mut rest = columns.as_slice();
        while let Some(first) = rest.first() {
            // Shortest run of up to four slots in which passes split the same letters differently.
            let mut run = first.clone();
            let mut taken = 1;
            for (n, next) in rest.iter().enumerate().take(4).skip(1) {
                run = run.followed_by(next);
                if self.split_differently(&run, first, next)
                    && self.adds_no_votes(&rest[..=n], &run)
                {
                    taken = n + 1;
                    break;
                }
            }
            apart.push(if taken > 1 { run } else { first.clone() });
            rest = &rest[taken..];
        }
        let mut out: Vec<Cells> = Vec::new();
        for next in apart {
            match out.last_mut() {
                Some(last) if self.one_word(last, &next) => *last = last.followed_by(&next),
                _ => out.push(next),
            }
        }
        out
    }

    /// Some pass wrote as one word exactly the letters another pass wrote as several, and these
    /// two passes reach from the first slot of the run to the last.
    fn split_differently(&self, run: &Cells, first: &Cells, last: &Cells) -> bool {
        let keys: Vec<String> = (0..self.passes.len()).map(|p| self.key(run, p)).collect();
        let whole = |p: usize| run.0[p].len() == 1;
        let reach =
            |cells: &Cells, p: usize, q: usize| !cells.0[p].is_empty() || !cells.0[q].is_empty();
        (0..keys.len()).filter(|&p| whole(p)).any(|p| {
            (0..keys.len()).any(|q| {
                run.0[q].len() > 1
                    && reach(first, p, q)
                    && reach(last, p, q)
                    && keys[q].replace(' ', "") == keys[p]
            })
        })
    }

    /// Passes that read the joined slot alike also read each of its parts alike.
    fn adds_no_votes(&self, parts: &[Cells], joined: &Cells) -> bool {
        (0..self.passes.len()).all(|p| {
            (0..p).all(|q| {
                self.key(joined, p) != self.key(joined, q)
                    || parts.iter().all(|c| self.key(c, p) == self.key(c, q))
            })
        })
    }

    /// At least half of the passes that heard both slots wrote them as one word, and passes
    /// agree on one slot, on the other and on the joined one alike, so joining changes no vote.
    fn one_word(&self, a: &Cells, b: &Cells) -> bool {
        let count = self.passes.len();
        let (mut both, mut joined) = (0, 0);
        for p in 0..count {
            let (left, right) = (
                &self.passes[p][a.0[p].clone()],
                &self.passes[p][b.0[p].clone()],
            );
            if let (Some(x), Some(y)) = (left.last(), right.first()) {
                both += 1;
                joined += usize::from(x.word == y.word);
            }
        }
        if joined == 0 || joined * 2 < both {
            return false;
        }
        let keys =
            |cells: &Cells| -> Vec<String> { (0..count).map(|p| self.key(cells, p)).collect() };
        let (left, right) = (keys(a), keys(b));
        (0..count).all(|p| (0..p).all(|q| (left[p] == left[q]) == (right[p] == right[q])))
            && self.adds_no_votes(&[a.clone(), b.clone()], &a.followed_by(b))
    }

    /// Time of each slot: the median of the passes behind its most common word, or of all its
    /// words when none leads. Slots stay in the order they were spoken; where medians disagree
    /// with it, the slot heard by fewer passes gives way.
    fn times(&self, columns: &[Cells]) -> Vec<(Time, Time)> {
        let mut out = Vec::with_capacity(columns.len());
        let mut support = Vec::with_capacity(columns.len());
        for cells in columns {
            let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for p in (0..self.passes.len()).filter(|&p| !cells.0[p].is_empty()) {
                groups.entry(self.key(cells, p)).or_default().push(p);
            }
            let most = groups.values().map(Vec::len).max().unwrap_or(0);
            let leaders: Vec<&Vec<usize>> = groups.values().filter(|g| g.len() == most).collect();
            let voters: Vec<usize> = match leaders.as_slice() {
                [only] => only.to_vec(),
                _ => groups.values().flatten().copied().collect(),
            };
            let runs = voters
                .iter()
                .map(|&p| &self.passes[p][cells.0[p].clone()])
                .filter_map(|run| Some((run.first()?.start, run.last()?.end)));
            let (starts, ends): (Vec<Time>, Vec<Time>) = runs.unzip();
            out.push((median(starts), median(ends)));
            support.push(most);
        }
        let mut order: Vec<usize> = (0..columns.len()).collect();
        order.sort_by_key(|&i| (Reverse(support[i]), i));
        let mut placed: BTreeMap<usize, Time> = BTreeMap::new();
        for i in order {
            let (mut start, end) = out[i];
            if let Some((_, &next)) = placed.range(i..).next() {
                start = start.min(next);
            }
            if let Some((_, &previous)) = placed.range(..i).next_back() {
                start = start.max(previous);
            }
            placed.insert(i, start);
            out[i] = (start, end.max(start));
        }
        out
    }

    fn vote(&self, cells: &Cells, heard: &[usize], start: Time, end: Time) -> Slot {
        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for &p in heard {
            groups.entry(self.key(cells, p)).or_default().push(p);
        }
        let total = heard.len() + self.only_inventions;
        if self.only_inventions > 0 {
            groups.entry(String::new()).or_default();
        }
        let mut variants: Vec<Variant> = groups
            .iter()
            .map(|(key, voters)| {
                let mut spellings: BTreeMap<String, usize> = BTreeMap::new();
                for &p in voters {
                    *spellings.entry(self.spelling(cells, p)).or_default() += 1;
                }
                // On a tie the later one in code order: lower case, ё, "что-то" over "что то".
                let common = spellings.into_iter().max_by_key(|(_, n)| *n);
                Variant {
                    text: common.map(|(text, _)| text).unwrap_or_default(),
                    passes: voters.len() + usize::from(key.is_empty()) * self.only_inventions,
                }
            })
            .collect();
        variants.sort_by(|a, b| {
            (Reverse(a.passes), a.text.is_empty(), &a.text).cmp(&(
                Reverse(b.passes),
                b.text.is_empty(),
                &b.text,
            ))
        });
        let leader = variants.iter().find(|v| !v.text.is_empty());
        let agreed = leader.map_or(0, |v| v.passes);
        let holds = agreed >= MIN_AGREED && total - agreed <= MAX_DISSENT;
        Slot {
            start,
            end,
            confirmed: leader.filter(|_| holds).map(|v| v.text.clone()),
            agreed,
            heard: total,
            variants,
        }
    }
}

/// One move of the alignment.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    /// The piece joins an existing slot.
    Share,
    /// The pass heard nothing in an existing slot.
    Skip,
    /// The piece gets a slot of its own.
    Alone,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(x: i64) -> Time {
        Time::from_millis(x)
    }

    /// Words as `(start ms, end ms, text)`.
    fn pass(name: &str, words: &[(i64, i64, &str)]) -> Pass {
        let word = |&(a, b, t): &(i64, i64, &str)| Word {
            start: ms(a),
            end: ms(b),
            text: t.into(),
            conf: None,
        };
        Pass {
            name: name.into(),
            words: words.iter().map(word).collect(),
            dropped: 0,
        }
    }

    /// Words of a phrase, 300 ms each, from `at` ms.
    fn say(at: i64, text: &str) -> Pass {
        let words: Vec<(i64, i64, &str)> = text
            .split_whitespace()
            .enumerate()
            .map(|(i, t)| (at + 300 * i as i64, at + 300 * i as i64 + 300, t))
            .collect();
        pass("p", &words)
    }

    fn all(passes: &[Pass]) -> Vec<Slot> {
        agree(passes, Time::ZERO, ms(3_600_000))
    }

    /// `word`, or `?word:2/other:1/-:3` for an unconfirmed slot (`-`: heard nothing).
    fn show(slots: &[Slot]) -> String {
        let slot = |s: &Slot| match &s.confirmed {
            Some(text) => text.clone(),
            None => {
                let list: Vec<String> = s
                    .variants
                    .iter()
                    .map(|v| {
                        let text = if v.text.is_empty() { "-" } else { &v.text };
                        format!("{text}:{}", v.passes)
                    })
                    .collect();
                format!("?{}", list.join("/"))
            }
        };
        slots.iter().map(slot).collect::<Vec<_>>().join(" | ")
    }

    fn check(slots: &[Slot]) {
        for s in slots {
            assert!(s.start <= s.end, "{s:?}");
            assert_eq!(s.variants.iter().map(|v| v.passes).sum::<usize>(), s.heard);
            assert_eq!(
                s.confirmed.is_some(),
                s.agreed >= 3 && s.heard - s.agreed <= 1,
                "{s:?}"
            );
        }
        assert!(slots.windows(2).all(|w| w[0].start <= w[1].start));
    }

    fn permutations(n: usize) -> Vec<Vec<usize>> {
        if n == 0 {
            return vec![Vec::new()];
        }
        let shorter = permutations(n - 1);
        let insert = |p: &Vec<usize>, at: usize| {
            let mut p = p.clone();
            p.insert(at, n - 1);
            p
        };
        shorter
            .iter()
            .flat_map(|p| (0..n).map(move |at| insert(p, at)))
            .collect()
    }

    /// Modelled on the caption that went wrong: "двигать" was shown, "бегать" was said.
    fn failure() -> Vec<Pass> {
        vec![
            pass(
                "raw +0.3s",
                &[
                    (29_500, 29_640, "А"),
                    (29_640, 30_100, "двигать"),
                    (30_100, 30_700, "начинаешь,"),
                    (30_900, 31_200, "вроде"),
                    (31_200, 31_700, "неплохо."),
                ],
            ),
            pass(
                "denoised +0.3s",
                &[
                    (29_460, 29_600, "а"),
                    (29_600, 30_060, "бегать"),
                    (30_060, 30_650, "начинаешь"),
                    (30_850, 31_180, "вроде"),
                    (31_180, 31_690, "неплохо"),
                ],
            ),
            pass(
                "speech band +0.3s",
                &[
                    (29_700, 29_800, "А"),
                    (29_800, 30_300, "бегать"),
                    (30_300, 30_900, "начинаешь,"),
                    (31_000, 31_400, "вроде"),
                    (31_400, 31_900, "не"),
                ],
            ),
            pass(
                "raw +2.5s",
                &[
                    (27_600, 28_000, "Ну"),
                    (28_000, 28_500, "вот."),
                    (29_480, 29_620, "А"),
                    (29_620, 30_120, "двигать"),
                    (30_120, 30_720, "начинаешь,"),
                    (30_880, 31_220, "вроде"),
                    (31_220, 31_720, "неплохо."),
                    (33_500, 33_900, "Да."),
                ],
            ),
            pass(
                "denoised +2.5s",
                &[
                    (27_650, 28_050, "Ну"),
                    (28_050, 28_520, "вот"),
                    (29_300, 29_450, "А"),
                    (29_450, 29_900, "бегать"),
                    (29_900, 30_500, "начинаешь"),
                    (30_700, 31_000, "вроде"),
                    (31_000, 31_500, "неплохо."),
                    (33_450, 33_850, "Да"),
                ],
            ),
            pass("speech band +2.5s", &[]),
        ]
    }

    #[test]
    fn competing_words_are_not_chosen() {
        let slots = agree(&failure(), ms(29_400), ms(32_800));
        check(&slots);
        assert_eq!(
            show(&slots),
            "А | ?бегать:3/двигать:2 | начинаешь | вроде | неплохо"
        );
        let slot = &slots[1];
        assert_eq!(
            (slot.agreed, slot.heard),
            (3, 5),
            "the empty pass is silent"
        );
        assert_eq!((slot.start, slot.end), (ms(29_600), ms(30_060)));
    }

    #[test]
    fn order_of_passes_does_not_matter() {
        let tricky = vec![
            say(1000, "да да да что-то не бегать"),
            say(1150, "да да что то небегать"),
            say(900, "Да, да, да кое-что бегать"),
            say(1300, "да что-то двигать да"),
            say(1000, "нет да да то не двигать"),
            say(1000, "да да да что-то не бегать"),
        ];
        // Equal words, different drops; a pass of inventions only; one with words elsewhere.
        let mut drops = failure();
        drops[5].dropped = 4;
        drops[1] = drops[0].clone();
        drops[1].dropped = 2;
        drops[2] = pass("w", &[(50_000, 50_300, "после")]);
        drops[2].dropped = 1;
        let range = (ms(29_400), ms(32_800));
        let whole = (Time::ZERO, ms(3_600_000));
        for (passes, (from, to)) in [(failure(), range), (tricky, whole), (drops, range)] {
            let expected = agree(&passes, from, to);
            check(&expected);
            assert!(!expected.is_empty());
            for order in permutations(passes.len()) {
                let mixed: Vec<Pass> = order.iter().map(|&i| passes[i].clone()).collect();
                assert_eq!(agree(&mixed, from, to), expected, "{order:?}");
            }
        }
    }

    #[test]
    fn case_punctuation_and_yo_do_not_divide() {
        let passes = [
            say(1000, "Ещё, ёлка!"),
            say(1000, "еще «елка»"),
            say(1000, "ещё... ёлка"),
        ];
        assert_eq!(show(&all(&passes)), "ещё | ёлка");
        // Nothing else is folded.
        let passes = [say(1000, "мой"), say(1000, "мои"), say(1000, "мой")];
        assert_eq!(show(&all(&passes)), "?мой:2/мои:1");
    }

    #[test]
    fn vote_thresholds() {
        let vote = |yes: usize, other: usize, silent: usize| {
            let mut passes = vec![say(1000, "раз бегать два"); yes];
            passes.extend(vec![say(1000, "раз двигать два"); other]);
            passes.extend(vec![say(1000, ""); silent]);
            all(&passes)[1].confirmed.is_some()
        };
        assert!(!vote(2, 0, 4), "two passes are too few");
        assert!(vote(3, 0, 3), "empty passes do not oppose");
        assert!(vote(3, 1, 2));
        assert!(!vote(3, 2, 1));
        assert!(!vote(3, 3, 0));
        assert!(!vote(4, 2, 0));
        assert!(vote(5, 1, 0));
        assert!(vote(6, 0, 0));
    }

    #[test]
    fn omission_is_dissent() {
        let with = say(1000, "мы не бегаем");
        let without = pass("p", &[(1000, 1300, "мы"), (1600, 1900, "бегаем")]);
        let mut passes = vec![with.clone(), with.clone(), with.clone(), without.clone()];
        assert_eq!(show(&all(&passes)), "мы | не | бегаем");
        passes.push(without);
        let slots = all(&passes);
        assert_eq!(show(&slots), "мы | ?не:3/-:2 | бегаем");
        // A word only one pass heard counts one vote, not the majority that heard nothing.
        let plain = say(1000, "раз два");
        let extra = say(1000, "раз два три");
        let slots = all(&[plain.clone(), plain.clone(), plain, extra]);
        assert_eq!(show(&slots), "раз | два | ?-:3/три:1");
        assert_eq!((slots[2].agreed, slots[2].heard), (1, 4));
    }

    #[test]
    fn repeated_words_stay_apart() {
        let three = say(1000, "да да да");
        assert_eq!(show(&all(&vec![three.clone(); 4])), "да | да | да");
        // The missing middle one is found by time.
        let two = pass("p", &[(1050, 1300, "да"), (1650, 1900, "да")]);
        let slots = all(&[three.clone(), three.clone(), three, two.clone(), two]);
        assert_eq!(show(&slots), "да | ?да:3/-:2 | да");
        // The same short word seconds apart is two events, not one agreement.
        let early = pass("p", &[(1000, 1200, "да")]);
        let late = pass("p", &[(3000, 3200, "да")]);
        let slots = all(&[early.clone(), early, late.clone(), late]);
        assert_eq!(show(&slots), "?да:2/-:2 | ?да:2/-:2");
    }

    #[test]
    fn drift_does_not_divide_a_phrase() {
        let text = "а бегать начинаешь вроде неплохо";
        let passes: Vec<Pass> = [0, 350, -300, 200, 400, -150]
            .iter()
            .map(|d| say(5000 + d, text))
            .collect();
        assert_eq!(show(&all(&passes)), text.replace(' ', " | "));
    }

    #[test]
    fn hyphens_do_not_divide_but_spelling_as_one_word_does() {
        let hyphen = pass("p", &[(1000, 1500, "что-то"), (1500, 1900, "было")]);
        let space = pass(
            "p",
            &[
                (1000, 1300, "что"),
                (1300, 1500, "то"),
                (1500, 1900, "было"),
            ],
        );
        let mixed = [
            hyphen.clone(),
            hyphen.clone(),
            hyphen.clone(),
            space.clone(),
        ];
        assert_eq!(show(&all(&mixed)), "что-то | было");
        let mixed = [hyphen.clone(), space.clone(), space.clone(), space];
        assert_eq!(show(&all(&mixed)), "что | то | было");
        // A pass that heard half of the word leaves the halves apart.
        let half = pass("p", &[(1000, 1300, "что"), (1500, 1900, "было")]);
        let slots = all(&[hyphen.clone(), hyphen.clone(), hyphen, half.clone(), half]);
        assert_eq!(show(&slots), "что | ?то:3/-:2 | было");

        let apart = say(1000, "он не бегать");
        let glued = pass("p", &[(1000, 1300, "он"), (1300, 1900, "небегать")]);
        let slots = all(&[apart.clone(), apart.clone(), apart, glued.clone(), glued]);
        assert_eq!(show(&slots), "он | ?не бегать:3/небегать:2");
        assert_eq!((slots[1].start, slots[1].end), (ms(1300), ms(1900)));
    }

    #[test]
    fn joining_slots_never_adds_agreement() {
        // "да" at the start and "да" at the end of "что-то" are two different moments.
        let long = pass("p", &[(1000, 2100, "что-то")]);
        let early = pass("p", &[(1000, 1300, "да")]);
        let late = pass("p", &[(1800, 2100, "да")]);
        let slots = all(&[long, early.clone(), early, late]);
        assert_eq!(show(&slots), "?да:2/что:1/-:1 | ?-:2/да:1/то:1");

        // The same next to passes that split the letters differently.
        let slots_of = |passes: &[Pass], columns: &[&[Option<usize>]]| {
            let mut table = Table::new(passes);
            table.columns = columns.iter().map(|c| c.to_vec()).collect();
            let cells = table
                .columns
                .iter()
                .map(|c| Cells::from_column(c))
                .collect();
            table.join(cells).len()
        };
        let (two, one) = (say(1000, "да да"), pass("p", &[(1000, 1600, "дада")]));
        let (a, b) = (Some(0), Some(1));
        let columns: [&[_]; 2] = [&[a, a], &[b, None]];
        assert_eq!(slots_of(&[two.clone(), one.clone()], &columns), 1);
        // Two more passes, sorted first and third, heard only one "да": not the same one.
        let passes = [say(1000, "да"), two, say(1300, "да"), one];
        let columns: [&[_]; 2] = [&[a, a, None, a], &[None, b, a, None]];
        assert_eq!(slots_of(&passes, &columns), 2);
    }

    #[test]
    fn a_word_exactly_at_its_reach_is_another_word() {
        let at = |a: i64| pass("p", &[(a, a + 200, "да")]);
        let near = all(&[at(1000), at(1000), at(1699)]);
        assert_eq!(show(&near), "да");
        let far = all(&[at(1000), at(1000), at(1700)]);
        assert_eq!(show(&far), "?да:2/-:1 | ?-:2/да:1");
    }

    #[test]
    fn words_without_letters_are_ignored() {
        let noisy = pass(
            "p",
            &[
                (900, 1000, "—"),
                (1000, 1300, "раз"),
                (1300, 1400, ""),
                (1400, 1500, "♪"),
            ],
        );
        let passes = [noisy, say(1000, "раз"), say(1000, "раз"), say(1000, "...")];
        let slots = all(&passes);
        assert_eq!(show(&slots), "раз");
        assert_eq!(slots[0].heard, 3);
    }

    /// Measured on a skipping rope without speech: three passes gave the same phrase, the other
    /// three only subtitle credits, which were dropped.
    #[test]
    fn inventions_are_dissent_and_silence_is_not() {
        let phrase = say(1000, "раз два");
        let invented = |mut pass: Pass| {
            pass.dropped = 3;
            pass
        };
        let mixed = |other: Pass| {
            let mut passes = vec![phrase.clone(); 3];
            passes.extend(vec![other; 3]);
            passes
        };
        let slots = all(&mixed(invented(say(0, ""))));
        check(&slots);
        assert_eq!(show(&slots), "?раз:3/-:3 | ?два:3/-:3");
        assert_eq!((slots[0].agreed, slots[0].heard), (3, 6));
        let slots = all(&mixed(say(0, "")));
        assert_eq!(show(&slots), "раз | два");
        assert_eq!(slots[0].heard, 3);

        // The same when the pass has words, but only outside the range.
        let outside = pass("w", &[(5000, 5300, "после")]);
        let near = |passes: &[Pass]| show(&agree(passes, ms(900), ms(2000)));
        assert_eq!(near(&mixed(outside.clone())), "раз | два");
        assert_eq!(near(&mixed(invented(outside))), "?раз:3/-:3 | ?два:3/-:3");
        // One such pass is the one dissent allowed; drops next to heard words change nothing.
        let mut passes = vec![invented(phrase.clone()); 3];
        passes.push(invented(say(0, "")));
        assert_eq!(show(&all(&passes)), "раз | два");
        // Inventions alone are not speech.
        assert!(all(&vec![invented(say(0, "")); 6]).is_empty());
    }

    #[test]
    fn range_edges_and_wide_context() {
        // The word starts at the edge; two passes place it wholly before.
        let at = |a: i64| pass("p", &[(a, a + 200, "бегать"), (a + 500, a + 900, "вроде")]);
        let passes = [at(1000), at(1020), at(1050), at(1000), at(780), at(700)];
        let slots = agree(&passes, ms(1000), ms(3000));
        assert_eq!(show(&slots), "бегать | вроде");
        assert_eq!((slots[0].agreed, slots[0].heard), (6, 6));
        // Half-open: a slot whose middle is `to` is outside.
        assert!(agree(&vec![say(1000, "раз"); 3], ms(0), ms(1150)).is_empty());
        assert_eq!(
            agree(&vec![say(1000, "раз"); 3], ms(1150), ms(1151)).len(),
            1
        );

        // Speech outside the range neither shows up nor makes a pass count as heard.
        let wide = pass(
            "w",
            &[(100, 400, "до"), (1000, 1300, "раз"), (5000, 5300, "после")],
        );
        let outside = pass("o", &[(100, 400, "до"), (5000, 5300, "после")]);
        let passes = [
            wide.clone(),
            wide,
            say(1000, "раз"),
            outside.clone(),
            outside,
        ];
        let slots = agree(&passes, ms(900), ms(2000));
        assert_eq!(show(&slots), "раз");
        assert_eq!((slots[0].agreed, slots[0].heard), (3, 3));
    }

    #[test]
    fn words_of_different_passes_follow_time() {
        let (early, late) = (say(1000, "раз"), say(5000, "после"));
        let both = pass("p", &[(1000, 1300, "раз"), (5000, 5300, "после")]);
        let slots = all(&[late.clone(), late.clone(), early.clone(), early.clone()]);
        assert_eq!(show(&slots), "?раз:2/-:2 | ?после:2/-:2");
        assert_eq!((slots[0].start, slots[1].start), (ms(1000), ms(5000)));
        let slots = all(&[late.clone(), late, early.clone(), early, both]);
        assert_eq!(show(&slots), "?раз:3/-:2 | ?после:3/-:2");
    }

    #[test]
    fn nothing_or_one_pass() {
        assert!(all(&[]).is_empty());
        assert!(all(&[say(0, ""), say(0, "")]).is_empty());
        let slots = all(&[say(1000, "раз два"), say(0, "")]);
        assert_eq!(show(&slots), "?раз:1 | ?два:1");
        check(&slots);
    }

    #[test]
    fn times_are_robust_and_ordered() {
        // One pass stretches the word over the pause before it.
        let good = pass("p", &[(2000, 2400, "бегать"), (2400, 2700, "вроде")]);
        let bad = pass("p", &[(500, 2400, "бегать"), (2400, 2700, "вроде")]);
        let slots = all(&[good.clone(), good.clone(), bad, good]);
        assert_eq!((slots[0].start, slots[0].end), (ms(2000), ms(2400)));

        // Broken times cannot panic or put slots out of order.
        let broken = Pass {
            name: "x".into(),
            words: [(i64::MAX, i64::MIN), (i64::MIN, i64::MAX), (0, -5)]
                .iter()
                .map(|&(a, b)| Word {
                    start: Time(a),
                    end: Time(b),
                    text: "что-то".into(),
                    conf: None,
                })
                .collect(),
            dropped: 0,
        };
        let passes = [broken.clone(), say(1000, "что-то да"), broken];
        check(&agree(&passes, Time(i64::MIN), Time(i64::MAX)));
    }

    /// Dense speech with drift, omissions and wrong words: every slot still belongs to one
    /// spoken word, and no confirmed word is wrong.
    #[test]
    fn dense_speech() {
        let mut seed = 7u64;
        let mut random = |n: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        };
        let vocabulary = [
            "а",
            "и",
            "да",
            "не",
            "вроде",
            "бегать",
            "начинаешь",
            "потом",
            "лошадь",
        ];
        let spoken: Vec<&str> = (0..200).map(|_| vocabulary[random(9) as usize]).collect();
        let passes: Vec<Pass> = (0..6)
            .map(|_| {
                let shift = random(300) as i64;
                let mut words = Vec::new();
                for (i, &text) in spoken.iter().enumerate() {
                    let at = 1000 + 300 * i as i64 + shift + random(80) as i64;
                    match random(30) {
                        0 => {}
                        1 => words.push((at, at + 280, "ошибка")),
                        _ => words.push((at, at + 280, text)),
                    }
                }
                pass("p", &words)
            })
            .collect();
        let begun = std::time::Instant::now();
        let slots = all(&passes);
        // Generous: an unoptimised build on a busy machine; optimised it is milliseconds.
        assert!(begun.elapsed().as_secs() < 5, "{:?}", begun.elapsed());
        check(&slots);
        println!("{} slots in {:?}", slots.len(), begun.elapsed());
        let confirmed: Vec<&str> = slots
            .iter()
            .filter_map(|s| s.confirmed.as_deref())
            .collect();
        assert!(confirmed.len() > 180, "{}", confirmed.len());
        // The confirmed words appear in the spoken order.
        let mut rest = spoken.iter();
        for word in &confirmed {
            assert!(rest.any(|s| s == word), "{word}");
        }
    }

    #[test]
    fn serde_round_trip() {
        let (from, to) = (ms(29_400), ms(32_800));
        let passes = failure();
        let hearing = Hearing {
            version: HEARING_VERSION,
            model: "whisper.cpp test".into(),
            from,
            to,
            slots: agree(&passes, from, to),
            passes,
        };
        let json = serde_json::to_string(&hearing).unwrap();
        assert_eq!(serde_json::from_str::<Hearing>(&json).unwrap(), hearing);
        // Written before `dropped` existed.
        let old = json.replace(",\"dropped\":0", "");
        assert!(!old.contains("dropped"));
        assert_eq!(serde_json::from_str::<Hearing>(&old).unwrap(), hearing);
    }
}
