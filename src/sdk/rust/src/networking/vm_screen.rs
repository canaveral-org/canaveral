//! The screen of a virtual machine as pictures, and its keyboard and pointer.
//! The API carries RFB 3.8, the protocol of a VNC viewer; this is the viewer's
//! half of it.

use crate::{transport::invalid_frame, CanaveralClient, Error, NetworkStream};
use std::{collections::VecDeque, future::Future, sync::Arc};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
};
use uuid::Uuid;

/// The largest width and height that a machine may show.
const MAX_SIDE: u16 = 4096;
const MAX_TEXT: usize = 1 << 20;
const TILE: usize = 16;
const PIXEL: usize = 4;

const RAW: i32 = 0;
const COPY_RECT: i32 = 1;
const HEXTILE: i32 = 5;
const DESKTOP_SIZE: i32 = -223;

/// What the screen shows at one moment.
#[derive(Clone, Eq, PartialEq)]
pub struct ScreenPicture {
    pub width: u16,
    pub height: u16,
    /// Rows from the top, each pixel as blue, green, red and an opaque 255.
    pub pixels: Vec<u8>,
}

impl std::fmt::Debug for ScreenPicture {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "ScreenPicture({} × {})", self.width, self.height)
    }
}

/// What a person does at the machine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScreenInput {
    /// An X11 keysym that goes down or up.
    Key { keysym: u32, down: bool },
    /// Where the pointer is, and the buttons held: 1 for the first, 2 for the
    /// middle and 4 for the second one. 8 and 16 are one step of the wheel up
    /// and down.
    Pointer { x: u16, y: u16, buttons: u8 },
}

/// The keyboard and pointer of a [`VmScreen`].
#[derive(Clone, Debug)]
pub struct ScreenControls(mpsc::UnboundedSender<ScreenInput>);

impl ScreenControls {
    pub fn send(&self, input: ScreenInput) {
        // After the end there is nobody to tell; `VmScreen::next` says why.
        let _ = self.0.send(input);
    }
}

/// The screen of a running virtual machine, on the program's tokio runtime.
/// Dropping it ends the connection.
#[derive(Debug)]
pub struct VmScreen {
    inputs: mpsc::UnboundedSender<ScreenInput>,
    pictures: watch::Receiver<Option<Arc<ScreenPicture>>>,
    task: Option<JoinHandle<Error>>,
}

impl VmScreen {
    /// Connects. A refusal, such as for a machine that is off, shows here.
    pub async fn open(
        client: &CanaveralClient,
        organisation_id: Uuid,
        project_id: Uuid,
        vm_id: Uuid,
    ) -> Result<Self, Error> {
        let stream = client
            .open_vm_screen(organisation_id, project_id, vm_id)
            .await?;
        Ok(Self::on(stream))
    }

    fn on(wire: impl Wire + Send + 'static) -> Self {
        let (inputs, input) = mpsc::unbounded_channel();
        let (sender, pictures) = watch::channel(None);
        Self {
            inputs,
            pictures,
            task: Some(tokio::spawn(view(wire, input, sender))),
        }
    }

    /// The keyboard and pointer, for beside the task that waits in `next`.
    pub fn controls(&self) -> ScreenControls {
        ScreenControls(self.inputs.clone())
    }

    /// The next picture that differs from the last one. Pictures that the
    /// caller was too slow for are left out. The error says why the screen
    /// ended, and after it there are no more.
    pub async fn next(&mut self) -> Result<Arc<ScreenPicture>, Error> {
        while self.pictures.changed().await.is_ok() {
            if let Some(picture) = self.pictures.borrow_and_update().clone() {
                return Ok(picture);
            }
        }
        match self.task.take() {
            Some(task) => Err(task.await.unwrap_or(Error::Closed { code: None })),
            None => Err(Error::Closed { code: None }),
        }
    }
}

impl Drop for VmScreen {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// The connection, or a stand-in for it. Waiting for `read` can be given up.
trait Wire {
    fn read(&mut self) -> impl Future<Output = Result<Option<Vec<u8>>, Error>> + Send;
    fn write(&mut self, data: &[u8]) -> impl Future<Output = Result<(), Error>> + Send;
}

impl Wire for NetworkStream {
    fn read(&mut self) -> impl Future<Output = Result<Option<Vec<u8>>, Error>> + Send {
        self.read()
    }

    fn write(&mut self, data: &[u8]) -> impl Future<Output = Result<(), Error>> + Send {
        self.write(data)
    }
}

/// Shows the screen until it ends, and says why it did.
async fn view(
    mut wire: impl Wire,
    mut inputs: mpsc::UnboundedReceiver<ScreenInput>,
    pictures: watch::Sender<Option<Arc<ScreenPicture>>>,
) -> Error {
    let mut viewer = Viewer::default();
    let mut waiting = Vec::new();
    loop {
        let read = tokio::select! {
            read = wire.read() => Some(read),
            // Nothing can be typed before the screen is there.
            count = inputs.recv_many(&mut waiting, 64), if viewer.ready() => {
                if count == 0 {
                    return Error::Closed { code: None };
                }
                None
            }
        };
        let mut answer = Vec::new();
        match read {
            Some(Ok(Some(bytes))) => match viewer.receive(&bytes, &mut answer) {
                Ok(true) => {
                    pictures.send_replace(Some(Arc::new(viewer.picture.clone())));
                }
                Ok(false) => {}
                Err(error) => return error,
            },
            Some(Ok(None)) => return Error::Closed { code: None },
            Some(Err(error)) => return error,
            None => encode(&mut waiting, &mut answer),
        }
        if !answer.is_empty() {
            if let Err(error) = wire.write(&answer).await {
                return error;
            }
        }
    }
}

/// Writes the inputs, and of a movement only where it ended.
fn encode(inputs: &mut Vec<ScreenInput>, out: &mut Vec<u8>) {
    let mut rest = inputs.drain(..).peekable();
    while let Some(input) = rest.next() {
        match input {
            ScreenInput::Key { keysym, down } => {
                out.extend([4, u8::from(down), 0, 0]);
                out.extend(keysym.to_be_bytes());
            }
            ScreenInput::Pointer { x, y, buttons } => {
                if matches!(
                    rest.peek(),
                    Some(ScreenInput::Pointer { buttons: next, .. }) if *next == buttons
                ) {
                    continue;
                }
                out.extend([5, buttons]);
                out.extend(x.to_be_bytes());
                out.extend(y.to_be_bytes());
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Area {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

/// What the next bytes are.
#[derive(Clone, Copy, Default)]
enum Expect {
    #[default]
    Version,
    Security,
    SecurityResult,
    Screen,
    Message,
    /// The rest of a text that nobody reads.
    Text(usize),
    /// This many rectangles of an update.
    Rectangles(u16),
    Raw {
        area: Area,
        row: usize,
        left: u16,
    },
    Hextile {
        area: Area,
        tile: usize,
        colors: [[u8; PIXEL]; 2],
        left: u16,
    },
}

/// The viewer's half of the protocol, without a connection.
struct Viewer {
    expect: Expect,
    waiting: VecDeque<u8>,
    picture: ScreenPicture,
}

impl Default for Viewer {
    fn default() -> Self {
        Self {
            expect: Expect::Version,
            waiting: VecDeque::new(),
            picture: ScreenPicture {
                width: 0,
                height: 0,
                pixels: Vec::new(),
            },
        }
    }
}

fn number(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .fold(0, |sum, byte| sum << 8 | usize::from(*byte))
}

fn opaque(pixel: &[u8]) -> [u8; PIXEL] {
    [pixel[0], pixel[1], pixel[2], u8::MAX]
}

impl Viewer {
    fn ready(&self) -> bool {
        !matches!(
            self.expect,
            Expect::Version | Expect::Security | Expect::SecurityResult | Expect::Screen
        )
    }

    /// Takes what arrived and adds what to answer. True after a whole update.
    fn receive(&mut self, bytes: &[u8], answer: &mut Vec<u8>) -> Result<bool, Error> {
        self.waiting.extend(bytes);
        let mut updated = false;
        while let Some(whole) = self.step(answer)? {
            updated |= whole;
        }
        Ok(updated)
    }

    /// The first `count` bytes, if they are all here.
    fn peek(&mut self, count: usize) -> Option<&[u8]> {
        if self.waiting.len() < count {
            return None;
        }
        Some(&self.waiting.make_contiguous()[..count])
    }

    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let bytes = self.peek(N)?.try_into().expect("N bytes");
        self.waiting.drain(..N);
        Some(bytes)
    }

    fn ask(&self, incremental: bool, answer: &mut Vec<u8>) {
        answer.extend([3, u8::from(incremental), 0, 0, 0, 0]);
        answer.extend(self.picture.width.to_be_bytes());
        answer.extend(self.picture.height.to_be_bytes());
    }

    fn resize(&mut self, width: usize, height: usize) -> Result<(), Error> {
        let side = |side| {
            u16::try_from(side)
                .ok()
                .filter(|side| (1..=MAX_SIDE).contains(side))
                .ok_or_else(invalid_frame)
        };
        self.picture = ScreenPicture {
            width: side(width)?,
            height: side(height)?,
            pixels: [0, 0, 0, u8::MAX].repeat(width * height),
        };
        Ok(())
    }

    /// Reads one part. `None` waits for more bytes.
    fn step(&mut self, answer: &mut Vec<u8>) -> Result<Option<bool>, Error> {
        match self.expect {
            Expect::Version => {
                let Some(version) = self.take::<12>() else {
                    return Ok(None);
                };
                if &version != b"RFB 003.008\n" {
                    return Err(invalid_frame());
                }
                answer.extend(version);
                self.expect = Expect::Security;
            }
            Expect::Security => {
                let Some(count) = self.peek(1).map(|bytes| usize::from(bytes[0])) else {
                    return Ok(None);
                };
                let Some(kinds) = self.peek(1 + count) else {
                    return Ok(None);
                };
                // 1 asks for nothing more: the API has already checked who
                // this is. No kinds at all is a refusal.
                if !kinds[1..].contains(&1) {
                    return Err(invalid_frame());
                }
                self.waiting.drain(..1 + count);
                answer.push(1);
                self.expect = Expect::SecurityResult;
            }
            Expect::SecurityResult => {
                let Some(result) = self.take::<4>() else {
                    return Ok(None);
                };
                if result != [0; 4] {
                    return Err(invalid_frame());
                }
                // Others may watch at the same time.
                answer.push(1);
                self.expect = Expect::Screen;
            }
            Expect::Screen => {
                let Some(length) = self.peek(24).map(|bytes| number(&bytes[20..])) else {
                    return Ok(None);
                };
                if length > MAX_TEXT {
                    return Err(invalid_frame());
                }
                let Some(start) = self.peek(24 + length) else {
                    return Ok(None);
                };
                let (width, height) = (number(&start[..2]), number(&start[2..4]));
                self.waiting.drain(..24 + length);
                self.resize(width, height)?;
                // 32 bits a pixel, of which 24 count, in the picture's order.
                answer.extend([0, 0, 0, 0]);
                answer.extend([32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]);
                let encodings = [COPY_RECT, HEXTILE, RAW, DESKTOP_SIZE];
                answer.extend([2, 0, 0, encodings.len() as u8]);
                answer.extend(encodings.iter().flat_map(|encoding| encoding.to_be_bytes()));
                self.ask(false, answer);
                self.expect = Expect::Message;
            }
            Expect::Message => {
                let Some(kind) = self.peek(1).map(|bytes| bytes[0]) else {
                    return Ok(None);
                };
                match kind {
                    0 => {
                        let Some(start) = self.take::<4>() else {
                            return Ok(None);
                        };
                        self.expect = Expect::Rectangles(number(&start[2..]) as u16);
                    }
                    // The bell.
                    2 => drop(self.waiting.pop_front()),
                    // What the machine's clipboard holds.
                    3 => {
                        let Some(start) = self.take::<8>() else {
                            return Ok(None);
                        };
                        let length = number(&start[4..]);
                        if length > MAX_TEXT {
                            return Err(invalid_frame());
                        }
                        self.expect = Expect::Text(length);
                    }
                    _ => return Err(invalid_frame()),
                }
            }
            Expect::Text(left) => {
                let part = left.min(self.waiting.len());
                self.waiting.drain(..part);
                if part < left {
                    self.expect = Expect::Text(left - part);
                    return Ok(None);
                }
                self.expect = Expect::Message;
            }
            Expect::Rectangles(0) => {
                self.ask(true, answer);
                self.expect = Expect::Message;
                return Ok(Some(true));
            }
            Expect::Rectangles(count) => return self.rectangle(count - 1),
            Expect::Raw { area, row, left } => {
                let size = area.width * PIXEL;
                if row == area.height || size == 0 {
                    self.expect = Expect::Rectangles(left);
                    return Ok(Some(false));
                }
                if self.waiting.len() < size {
                    return Ok(None);
                }
                let start = self.offset(area.x, area.y + row);
                let pixels = self.waiting.make_contiguous();
                let target = &mut self.picture.pixels[start..start + size];
                target.copy_from_slice(&pixels[..size]);
                for pixel in target.as_chunks_mut::<PIXEL>().0 {
                    pixel[3] = u8::MAX;
                }
                self.waiting.drain(..size);
                self.expect = Expect::Raw {
                    area,
                    row: row + 1,
                    left,
                };
            }
            Expect::Hextile {
                area,
                tile,
                colors,
                left,
            } => {
                let columns = area.width.div_ceil(TILE);
                if tile == columns * area.height.div_ceil(TILE) {
                    self.expect = Expect::Rectangles(left);
                    return Ok(Some(false));
                }
                let (x, y) = (tile % columns * TILE, tile / columns * TILE);
                let part = Area {
                    x: area.x + x,
                    y: area.y + y,
                    width: TILE.min(area.width - x),
                    height: TILE.min(area.height - y),
                };
                let Some(colors) = self.tile(part, colors)? else {
                    return Ok(None);
                };
                self.expect = Expect::Hextile {
                    area,
                    tile: tile + 1,
                    colors,
                    left,
                };
            }
        }
        Ok(Some(false))
    }

    /// Starts one rectangle, after which `left` more follow.
    fn rectangle(&mut self, left: u16) -> Result<Option<bool>, Error> {
        let Some(start) = self.peek(12) else {
            return Ok(None);
        };
        let area = Area {
            x: number(&start[..2]),
            y: number(&start[2..4]),
            width: number(&start[4..6]),
            height: number(&start[6..8]),
        };
        let encoding = i32::from_be_bytes(start[8..12].try_into().expect("four bytes"));
        if encoding != DESKTOP_SIZE {
            self.check(area)?;
        }
        self.expect = match encoding {
            RAW => Expect::Raw { area, row: 0, left },
            HEXTILE => Expect::Hextile {
                area,
                tile: 0,
                colors: [[0, 0, 0, u8::MAX]; 2],
                left,
            },
            COPY_RECT => {
                let Some(source) = self.peek(16) else {
                    return Ok(None);
                };
                let from = Area {
                    x: number(&source[12..14]),
                    y: number(&source[14..16]),
                    ..area
                };
                self.check(from)?;
                self.copy(from, area);
                self.waiting.drain(..4);
                Expect::Rectangles(left)
            }
            DESKTOP_SIZE => {
                self.resize(area.width, area.height)?;
                Expect::Rectangles(left)
            }
            _ => return Err(invalid_frame()),
        };
        self.waiting.drain(..12);
        Ok(Some(false))
    }

    fn check(&self, area: Area) -> Result<(), Error> {
        if area.x + area.width > self.picture.width.into()
            || area.y + area.height > self.picture.height.into()
        {
            return Err(invalid_frame());
        }
        Ok(())
    }

    fn offset(&self, x: usize, y: usize) -> usize {
        (y * usize::from(self.picture.width) + x) * PIXEL
    }

    fn copy(&mut self, from: Area, to: Area) {
        let size = from.width * PIXEL;
        let mut row = |row: usize| {
            let source = self.offset(from.x, from.y + row);
            let target = self.offset(to.x, to.y + row);
            self.picture
                .pixels
                .copy_within(source..source + size, target);
        };
        // The two may overlap.
        if to.y > from.y {
            (0..from.height).rev().for_each(&mut row);
        } else {
            (0..from.height).for_each(&mut row);
        }
    }

    fn fill(&mut self, area: Area, color: [u8; PIXEL]) {
        for y in area.y..area.y + area.height {
            let start = self.offset(area.x, y);
            let row = &mut self.picture.pixels[start..start + area.width * PIXEL];
            row.as_chunks_mut().0.fill(color);
        }
    }

    /// Reads one tile, once all of it is here. Returns the background and the
    /// foreground, which the next tile can use again.
    fn tile(
        &mut self,
        area: Area,
        mut colors: [[u8; PIXEL]; 2],
    ) -> Result<Option<[[u8; PIXEL]; 2]>, Error> {
        const RAW_PIXELS: u8 = 1;
        const BACKGROUND: u8 = 2;
        const FOREGROUND: u8 = 4;
        const PARTS: u8 = 8;
        const COLORED: u8 = 16;
        let Some(kind) = self.peek(1).map(|bytes| bytes[0]) else {
            return Ok(None);
        };
        if kind & RAW_PIXELS != 0 {
            let size = area.width * PIXEL;
            let whole = 1 + size * area.height;
            let Some(pixels) = self.peek(whole).map(<[u8]>::to_vec) else {
                return Ok(None);
            };
            for (row, line) in pixels[1..].chunks_exact(size).enumerate() {
                let start = self.offset(area.x, area.y + row);
                let row = &mut self.picture.pixels[start..start + size];
                row.copy_from_slice(line);
                for pixel in row.as_chunks_mut::<PIXEL>().0 {
                    pixel[3] = u8::MAX;
                }
            }
            self.waiting.drain(..whole);
            return Ok(Some(colors));
        }
        let mut length = 1;
        for (flag, color) in [BACKGROUND, FOREGROUND].into_iter().zip(&mut colors) {
            if kind & flag != 0 {
                let Some(bytes) = self.peek(length + PIXEL) else {
                    return Ok(None);
                };
                *color = opaque(&bytes[length..]);
                length += PIXEL;
            }
        }
        let mut parts = Vec::new();
        if kind & PARTS != 0 {
            let Some(count) = self
                .peek(length + 1)
                .map(|bytes| usize::from(bytes[length]))
            else {
                return Ok(None);
            };
            length += 1;
            let color = if kind & COLORED != 0 { PIXEL } else { 0 };
            let Some(bytes) = self.peek(length + count * (color + 2)) else {
                return Ok(None);
            };
            for part in bytes[length..].chunks_exact(color + 2) {
                let (place, size) = (part[color], part[color + 1]);
                let inner = Area {
                    x: usize::from(place >> 4),
                    y: usize::from(place & 15),
                    width: usize::from(size >> 4) + 1,
                    height: usize::from(size & 15) + 1,
                };
                if inner.x + inner.width > area.width || inner.y + inner.height > area.height {
                    return Err(invalid_frame());
                }
                parts.push((
                    Area {
                        x: area.x + inner.x,
                        y: area.y + inner.y,
                        ..inner
                    },
                    if color == 0 { colors[1] } else { opaque(part) },
                ));
            }
            length += count * (color + 2);
        }
        self.fill(area, colors[0]);
        for (part, color) in parts {
            self.fill(part, color);
        }
        self.waiting.drain(..length);
        Ok(Some(colors))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn greeting(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = b"RFB 003.008\n\x01\x01\0\0\0\0".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.extend([0; 16]);
        bytes.extend(4_u32.to_be_bytes());
        bytes.extend(b"test");
        bytes
    }

    fn update(rectangles: &[(&[u16; 4], i32, &[u8])]) -> Vec<u8> {
        let mut bytes = vec![0, 0];
        bytes.extend((rectangles.len() as u16).to_be_bytes());
        for (area, encoding, data) in rectangles {
            bytes.extend(area.iter().flat_map(|side| side.to_be_bytes()));
            bytes.extend(encoding.to_be_bytes());
            bytes.extend(*data);
        }
        bytes
    }

    fn at(viewer: &Viewer, x: usize, y: usize) -> [u8; PIXEL] {
        let start = viewer.offset(x, y);
        viewer.picture.pixels[start..start + PIXEL]
            .try_into()
            .unwrap()
    }

    /// Every kind of update, whole and in pieces of one byte.
    #[test]
    fn a_picture_is_the_same_however_its_bytes_arrive() {
        let raw: Vec<u8> = (0..8).collect();
        // A background with one part in the foreground, one tile that keeps
        // both, one with a part of its own color and one of raw pixels.
        let mut tiles = vec![2 | 4 | 8, 1, 1, 1, 0, 2, 2, 2, 0, 1, 0x12, 0x10];
        tiles.extend([8, 1, 0x00, 0x00]);
        tiles.extend([8 | 16, 1, 3, 3, 3, 0, 0x00, 0xf0]);
        tiles.push(1);
        tiles.extend([9; 4 * PIXEL]);
        let bytes = [
            greeting(20, 17),
            vec![2],
            [&[3, 0, 0, 0, 0, 0, 0, 5][..], b"hello"].concat(),
            update(&[(&[1, 2, 2, 1], RAW, &raw)]),
            update(&[(&[3, 3, 2, 1], COPY_RECT, &[0, 1, 0, 2])]),
            update(&[(&[0, 0, 20, 17], HEXTILE, &tiles)]),
        ]
        .concat();

        let mut whole = Viewer::default();
        let mut answer = Vec::new();
        assert!(whole.receive(&bytes, &mut answer).unwrap());
        assert_eq!(at(&whole, 0, 0), [1, 1, 1, 255]);
        assert_eq!(at(&whole, 1, 2), [2, 2, 2, 255]);
        assert_eq!(at(&whole, 2, 2), [2, 2, 2, 255]);
        assert_eq!(at(&whole, 3, 2), [1, 1, 1, 255]);
        assert_eq!(at(&whole, 16, 0), [2, 2, 2, 255]);
        assert_eq!(at(&whole, 17, 0), [1, 1, 1, 255]);
        assert_eq!(at(&whole, 15, 16), [3, 3, 3, 255]);
        assert_eq!(at(&whole, 19, 16), [9, 9, 9, 255]);

        let mut pieces = Viewer::default();
        let mut parts = Vec::new();
        let updates = bytes
            .iter()
            .filter(|byte| pieces.receive(&[**byte], &mut parts).unwrap())
            .count();
        assert_eq!(updates, 3);
        assert_eq!(pieces.picture, whole.picture);
        assert_eq!(parts, answer);
        // It asks for everything once, and then for what changes.
        assert_eq!(answer[..14], *b"RFB 003.008\n\x01\x01");
        let asks = [3, 1, 0, 0, 0, 0, 0, 20, 0, 17].repeat(3);
        assert!(answer.ends_with(&asks));
    }

    #[test]
    fn a_copy_may_overlap_and_a_new_size_starts_black() {
        let mut viewer = Viewer::default();
        let mut answer = Vec::new();
        let raw: Vec<u8> = (1..=3).flat_map(|row| [row; PIXEL]).collect();
        let bytes = [
            greeting(1, 4),
            update(&[
                (&[0, 0, 1, 3], RAW, &raw),
                (&[0, 1, 1, 3], COPY_RECT, &[0, 0, 0, 0]),
            ]),
        ]
        .concat();
        viewer.receive(&bytes, &mut answer).unwrap();
        let rows: Vec<_> = (0..4).map(|y| at(&viewer, 0, y)[0]).collect();
        assert_eq!(rows, [1, 1, 2, 3]);

        answer.clear();
        let bytes = update(&[(&[0, 0, 640, 480], DESKTOP_SIZE, &[])]);
        assert!(viewer.receive(&bytes, &mut answer).unwrap());
        assert_eq!((viewer.picture.width, viewer.picture.height), (640, 480));
        assert_eq!(at(&viewer, 639, 479), [0, 0, 0, 255]);
        assert_eq!(answer, [3, 1, 0, 0, 0, 0, 2, 128, 1, 224]);
    }

    #[test]
    fn what_a_machine_must_not_send_ends_the_screen() {
        let mut cases = vec![
            b"RFB 003.003\n".to_vec(),
            b"RFB 003.008\n\0".to_vec(),
            b"RFB 003.008\n\x01\x02".to_vec(),
            b"RFB 003.008\n\x01\x01\0\0\0\x01".to_vec(),
            greeting(0, 10),
            greeting(MAX_SIDE + 1, 10),
        ];
        for bad in [
            vec![1],
            vec![3, 0, 0, 0, 0xff, 0, 0, 0],
            update(&[(&[4, 0, 5, 1], RAW, &[])]),
            update(&[(&[0, 0, 8, 8], COPY_RECT, &[0, 1, 0, 0])]),
            update(&[(&[0, 0, 8, 8], HEXTILE, &[8, 1, 0x70, 0x10])]),
            update(&[(&[0, 0, 8, 8], 16, &[])]),
        ] {
            cases.push([greeting(8, 8), bad].concat());
        }
        for case in cases {
            let ended = Viewer::default().receive(&case, &mut Vec::new());
            assert!(ended.is_err(), "{case:?}");
        }
    }

    struct Line {
        from: mpsc::UnboundedReceiver<Vec<u8>>,
        to: mpsc::UnboundedSender<Vec<u8>>,
    }

    impl Wire for Line {
        async fn read(&mut self) -> Result<Option<Vec<u8>>, Error> {
            Ok(self.from.recv().await)
        }

        async fn write(&mut self, data: &[u8]) -> Result<(), Error> {
            let _ = self.to.send(data.to_vec());
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_person_sees_the_screen_and_types_until_it_ends() {
        let (machine, from) = mpsc::unbounded_channel();
        let (to, mut received) = mpsc::unbounded_channel();
        let mut screen = VmScreen::on(Line { from, to });
        let controls = screen.controls();
        // Typed too early, it waits for the screen.
        controls.send(ScreenInput::Key {
            keysym: 0xff0d,
            down: true,
        });
        for x in 0..3 {
            controls.send(ScreenInput::Pointer {
                x,
                y: 1,
                buttons: 0,
            });
        }
        controls.send(ScreenInput::Pointer {
            x: 2,
            y: 1,
            buttons: 1,
        });
        machine.send(greeting(2, 2)).unwrap();
        machine
            .send(update(&[(&[0, 0, 1, 1], RAW, &[7, 7, 7, 0])]))
            .unwrap();
        let picture = screen.next().await.unwrap();
        assert_eq!(picture.pixels[..PIXEL], [7, 7, 7, 255]);
        let typed = [
            &[4, 1, 0, 0, 0, 0, 0xff, 0x0d][..],
            &[5, 0, 0, 2, 0, 1],
            &[5, 1, 0, 2, 0, 1],
        ]
        .concat();
        while received.recv().await.unwrap() != typed {}

        drop(machine);
        assert!(matches!(screen.next().await, Err(Error::Closed { .. })));
        assert!(matches!(screen.next().await, Err(Error::Closed { .. })));
    }
}
