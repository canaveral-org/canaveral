use std::rc::Rc;

use super::*;

#[path = "../../../../src/canvas/tests/counter.rs"]
mod counter;
#[path = "../../../../src/canvas/tests/readout.rs"]
mod readout;

/// A graph with what decides about it.
pub(crate) struct Sample {
    pub canvas: Canvas,
    counters: Rc<counter::CounterState>,
    readouts: Rc<readout::ReadoutState>,
}

impl Sample {
    fn new() -> Self {
        let mut registry = Registry::default();
        let counters = counter::register(&mut registry);
        let readouts = readout::register(&mut registry);
        Self {
            canvas: Canvas::new(registry),
            counters,
            readouts,
        }
    }

    fn block(&mut self, id: u64, kind: &str, x: f32, y: f32) {
        self.canvas
            .observe_block_at(BlockId(id), kind, BlockPosition { x, y })
            .unwrap();
    }

    fn draft(&mut self, from: u64, output: &str, to: u64, input: &str) -> ConnectionId {
        let end = |block, port: &str| Endpoint {
            block: BlockId(block),
            port: port.into(),
        };
        self.canvas
            .draft_connection(end(from, output), end(to, input))
            .unwrap()
    }

    /// A line that its provider has applied.
    fn connect(&mut self, from: u64, output: &str, to: u64, input: &str) {
        let id = self.draft(from, output, to, input);
        self.canvas.submit_connection(id).unwrap();
        let submission = self.counters.submissions.borrow().last().unwrap().0;
        self.canvas.finish_connection(submission, Ok(())).unwrap();
    }
}

/// Three counters and two readouts, with a line in each state, and a block of
/// a kind that is not registered.
pub(crate) fn sample() -> Sample {
    let mut sample = Sample::new();
    sample.readouts.warning.set(true);
    let command = |label: &str, answer| Command {
        name: "sample",
        label: label.into(),
        answer,
    };
    let refusal = Refusal::new("Only its owner may do this.");
    sample.counters.commands.replace(vec![
        command("Count again", Ok(())),
        command("Start at zero", Err(refusal)),
    ]);
    for (id, x, y) in [(1, 0., 0.), (2, 0., 190.), (3, 0., 380.)] {
        sample.block(id, counter::KIND, x, y);
    }
    for (id, x, y) in [(4, 420., 60.), (5, 420., 280.)] {
        sample.block(id, readout::KIND, x, y);
    }
    sample.block(6, "stopwatch", 420., 470.);
    sample.connect(1, counter::OUTPUT, 4, readout::INPUT);
    sample.connect(2, counter::OUTPUT, 4, readout::MULTIPLE_INPUT);
    let busy = sample.draft(2, counter::OUTPUT, 5, readout::INPUT);
    sample.canvas.submit_connection(busy).unwrap();
    sample.draft(3, counter::OUTPUT, 5, readout::MULTIPLE_INPUT);
    sample
}

/// Half counters and half readouts, with lines spread over all of them.
pub(crate) fn many(blocks: u64, lines: u64) -> Sample {
    let mut sample = Sample::new();
    let half = blocks / 2;
    let columns = (blocks as f64).sqrt().ceil() as u64;
    for id in 0..blocks {
        let kind = if id < half {
            counter::KIND
        } else {
            readout::KIND
        };
        // Kinds take turns, so that most lines are as short as real ones.
        let place = if id < half {
            id * 2
        } else {
            (id - half) * 2 + 1
        };
        let (x, y) = (place % columns, place / columns);
        sample.block(id, kind, x as f32 * 340., y as f32 * 210.);
    }
    for line in 0..lines {
        let from = line % half;
        let to = half + (from + line / half * 3) % half;
        sample.connect(from, counter::OUTPUT, to, readout::MULTIPLE_INPUT);
    }
    sample
}
