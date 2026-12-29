//! The first program of a container that takes secrets as environment
//! variables: `launch NAME=/path/of/file… -- program argument…`. It reads
//! each file, sets the variable and becomes the program, with the same process
//! ID. So no container configuration ever holds a value.
//!
//! It runs inside images that may have no C library, so it uses none, and it
//! makes only system calls that every container may make. It allocates
//! nothing: names and values go into one fixed buffer.
#![no_std]
#![no_main]
#![no_builtins]

use core::arch::{asm, global_asm};

const DEFAULT_PATH: &[u8] = b"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// Eight secrets of 32 KiB with their names, and the longest program path.
const BUFFER: usize = 8 * (32 * 1024 + 512) + 8192;
const VARIABLES: usize = 512;
/// What a shell answers for the last two.
const SECRET_UNUSABLE: usize = 125;
const NOT_EXECUTABLE: usize = 126;
const NOT_FOUND: usize = 127;

const ENOENT: isize = -2;
const EINTR: isize = -4;
const ENOTDIR: isize = -20;

type Text = *const u8;

static mut MEMORY: [u8; BUFFER] = [0; BUFFER];
static mut ENVIRONMENT: [Text; VARIABLES] = [core::ptr::null(); VARIABLES];

#[cfg(target_arch = "x86_64")]
global_asm!(
    ".globl _start",
    "_start:",
    "xor ebp, ebp",
    "mov rdi, rsp",
    "and rsp, -16",
    "call {run}",
    "ud2",
    run = sym run
);
#[cfg(target_arch = "aarch64")]
global_asm!(
    ".globl _start",
    "_start:",
    "mov x29, xzr",
    "mov x30, xzr",
    "mov x0, sp",
    "and sp, x0, #-16",
    "bl {run}",
    "brk #1",
    run = sym run
);

#[cfg(target_arch = "x86_64")]
mod number {
    pub const READ: usize = 0;
    pub const WRITE: usize = 1;
    pub const CLOSE: usize = 3;
    pub const EXECVE: usize = 59;
    pub const EXIT: usize = 231;
    pub const OPENAT: usize = 257;
    pub const NOFOLLOW: usize = 0o400_000;
}
#[cfg(target_arch = "aarch64")]
mod number {
    pub const READ: usize = 63;
    pub const WRITE: usize = 64;
    pub const CLOSE: usize = 57;
    pub const EXECVE: usize = 221;
    pub const EXIT: usize = 94;
    pub const OPENAT: usize = 56;
    pub const NOFOLLOW: usize = 0o100_000;
}
const CLOEXEC: usize = 0o2_000_000;
const CURRENT_DIRECTORY: usize = -100_isize as usize;

unsafe fn call(number: usize, a: usize, b: usize, c: usize, d: usize) -> isize {
    let result: isize;
    #[cfg(target_arch = "x86_64")]
    asm!("syscall", inlateout("rax") number as isize => result, in("rdi") a, in("rsi") b,
         in("rdx") c, in("r10") d, lateout("rcx") _, lateout("r11") _, options(nostack));
    #[cfg(target_arch = "aarch64")]
    asm!("svc #0", in("x8") number, inlateout("x0") a as isize => result, in("x1") b,
         in("x2") c, in("x3") d, options(nostack));
    result
}

unsafe fn fail(message: &[u8], code: usize) -> ! {
    call(
        number::WRITE,
        2,
        message.as_ptr() as usize,
        message.len(),
        0,
    );
    loop {
        call(number::EXIT, code, 0, 0, 0);
    }
}

/// The fixed buffer, filled from the front.
struct Buffer {
    used: usize,
}

impl Buffer {
    unsafe fn at(&self) -> *mut u8 {
        (&raw mut MEMORY).cast::<u8>().add(self.used)
    }

    unsafe fn push(&mut self, byte: u8) -> bool {
        if self.used == BUFFER {
            return false;
        }
        *self.at() = byte;
        self.used += 1;
        true
    }

    unsafe fn text(&mut self, mut text: Text, end: u8) -> bool {
        while *text != 0 && *text != end {
            if !self.push(*text) {
                return false;
            }
            text = text.add(1);
        }
        true
    }

    unsafe fn bytes(&mut self, bytes: &[u8]) -> bool {
        let mut index = 0;
        while index < bytes.len() {
            if !self.push(*bytes.as_ptr().add(index)) {
                return false;
            }
            index += 1;
        }
        true
    }

    /// The whole file. A value with a NUL would be cut off, so it is refused.
    unsafe fn file(&mut self, path: Text) -> bool {
        let flags = number::NOFOLLOW | CLOEXEC;
        let file = call(number::OPENAT, CURRENT_DIRECTORY, path as usize, flags, 0);
        if file < 0 {
            return false;
        }
        loop {
            let free = BUFFER - self.used;
            if free == 0 {
                return false;
            }
            let count = call(number::READ, file as usize, self.at() as usize, free, 0);
            if count == EINTR {
                continue;
            }
            if count < 0 {
                return false;
            }
            if count == 0 {
                call(number::CLOSE, file as usize, 0, 0, 0);
                return self.push(0);
            }
            let end = self.used + count as usize;
            while self.used < end {
                if *self.at() == 0 {
                    return false;
                }
                self.used += 1;
            }
        }
    }
}

/// Whether both set the same variable.
unsafe fn same_name(mut one: Text, mut other: Text) -> bool {
    while *one == *other && *one != b'=' && *one != 0 {
        one = one.add(1);
        other = other.add(1);
    }
    *one == *other && *one == b'='
}

unsafe fn set(count: &mut usize, variable: Text) -> bool {
    let environment = (&raw mut ENVIRONMENT).cast::<Text>();
    let mut index = 0;
    while index < *count {
        if same_name(*environment.add(index), variable) {
            *environment.add(index) = variable;
            return true;
        }
        index += 1;
    }
    // The last place stays empty and ends the list.
    if *count + 1 == VARIABLES {
        return false;
    }
    *environment.add(*count) = variable;
    *count += 1;
    true
}

unsafe fn separates(text: Text) -> bool {
    *text == b'-' && *text.add(1) == b'-' && *text.add(2) == 0
}

unsafe extern "C" fn run(stack: *const usize) -> ! {
    let count = *stack;
    let arguments = stack.add(1).cast::<Text>();
    let mut inherited = arguments.add(count + 1);
    let mut buffer = Buffer { used: 0 };
    let mut variables = 0;
    while !(*inherited).is_null() {
        if !set(&mut variables, *inherited) {
            fail(
                b"canaveral: too many environment variables\n",
                SECRET_UNUSABLE,
            );
        }
        inherited = inherited.add(1);
    }
    let mut index = 1;
    while index < count && !separates(*arguments.add(index)) {
        let name = *arguments.add(index);
        let mut path = name;
        while *path != 0 && *path != b'=' {
            path = path.add(1);
        }
        let variable = buffer.at() as Text;
        if *path != b'='
            || !buffer.text(name, b'=')
            || !buffer.push(b'=')
            || !buffer.file(path.add(1))
            || !set(&mut variables, variable)
        {
            fail(
                b"canaveral: a secret cannot be an environment variable: it is missing or holds a zero byte\n",
                SECRET_UNUSABLE,
            );
        }
        index += 1;
    }
    if index + 1 >= count {
        fail(b"canaveral: no program to start\n", NOT_FOUND);
    }
    start(arguments.add(index + 1), &mut buffer)
}

unsafe fn execute(path: Text, arguments: *const Text) -> isize {
    let environment = (&raw const ENVIRONMENT) as usize;
    call(
        number::EXECVE,
        path as usize,
        arguments as usize,
        environment,
        0,
    )
}

/// Become the program. A name without a slash is looked for along `PATH`.
unsafe fn start(arguments: *const Text, buffer: &mut Buffer) -> ! {
    let program = *arguments;
    let mut slash = program;
    while *slash != 0 && *slash != b'/' {
        slash = slash.add(1);
    }
    let mut denied = false;
    if *slash == b'/' {
        let result = execute(program, arguments);
        denied = result != ENOENT && result != ENOTDIR;
    } else {
        let mut search = buffer.at() as Text;
        let mut index = 0;
        let mut own = false;
        while index < VARIABLES {
            let variable = *(&raw const ENVIRONMENT).cast::<Text>().add(index);
            if variable.is_null() {
                break;
            }
            if same_name(variable, b"PATH=".as_ptr()) {
                search = variable.add(5);
                own = true;
            }
            index += 1;
        }
        if !own && !(buffer.bytes(DEFAULT_PATH) && buffer.push(0)) {
            fail(b"canaveral: the program's path is too long\n", NOT_FOUND);
        }
        loop {
            let begin = buffer.used;
            let path = buffer.at();
            let mut end = search;
            while *end != 0 && *end != b':' {
                end = end.add(1);
            }
            // An empty entry means the working directory.
            let directory = if end == search {
                buffer.push(b'.')
            } else {
                buffer.text(search, b':')
            };
            if directory && buffer.push(b'/') && buffer.text(program, 0) && buffer.push(0) {
                let result = execute(path, arguments);
                denied |= result != ENOENT && result != ENOTDIR;
            }
            buffer.used = begin;
            if *end == 0 {
                break;
            }
            search = end.add(1);
        }
    }
    if denied {
        fail(
            b"canaveral: the program cannot be executed\n",
            NOT_EXECUTABLE,
        )
    }
    fail(b"canaveral: the program was not found\n", NOT_FOUND)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { fail(b"canaveral: the launcher failed\n", SECRET_UNUSABLE) }
}
