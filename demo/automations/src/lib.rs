//! The Automations extension's own engine, for the browser demo (`demo/README.md`). It is the one
//! an installed Irori runs as a process, with the page (`demo/engine.js`) in the place of the core.
//!
//! It speaks the lines of JSON it speaks with the core (`irori_protocol::engine`). The page puts
//! them in with [`hear`], lets the engine work with [`work`], and takes its lines with [`say`].
//! Its files, its clock and its chance are WASI's, which the page answers from memory.
//!
//! Nothing here waits: a browser's page can't. [`work`] does what there is to do and returns, so
//! the page calls it after each line, and every so often for the engine's timers.

use std::cell::RefCell;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, ReadHalf, WriteHalf};
use tokio::runtime::Runtime;
use tokio::task::LocalSet;

/// How much of a line the engine may be ahead of the page, or the page of the engine. A longer line
/// goes in pieces.
const PIPE: usize = 1024 * 1024;

/// How often [`work`] lets every task go on. A question takes a few turns to be answered: the
/// reader, the engine, a request to the core, the writer.
const TURNS: usize = 64;

struct Page {
    runtime: Runtime,
    /// The engine stays on one thread, which is all a page has.
    tasks: LocalSet,
    write: WriteHalf<DuplexStream>,
    read: ReadHalf<DuplexStream>,
    /// What the engine has not read yet.
    heard: Vec<u8>,
    /// What the engine said and the page has not taken yet.
    said: Vec<u8>,
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

/// Starts the engine. It then waits for `hello`. Answers whether it could.
#[unsafe(no_mangle)]
pub extern "C" fn start() -> bool {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    else {
        return false;
    };
    let (page, engine) = tokio::io::duplex(PIPE);
    let (read, write) = tokio::io::split(engine);
    let tasks = LocalSet::new();
    tasks.spawn_local(async move {
        let ended = irori_engine_automations::run_over(read, write).await;
        if let Err(error) = &ended {
            eprintln!("{error}");
        }
        // As its process does. The page then says that the extension is not running.
        std::process::exit(i32::from(ended.is_err()));
    });
    let (read, write) = tokio::io::split(page);
    PAGE.set(Some(Page {
        runtime,
        tasks,
        write,
        read,
        heard: Vec::new(),
        said: Vec::new(),
    }));
    true
}

/// Room for a line of `length` bytes. [`hear`] takes it back.
#[unsafe(no_mangle)]
pub extern "C" fn room(length: usize) -> *mut u8 {
    Box::into_raw(vec![0_u8; length].into_boxed_slice()).cast()
}

/// Gives the engine what is in the room, which is read at the next [`work`].
///
/// # Safety
/// `line` is from [`room`], called with the same `length`, and is not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hear(line: *mut u8, length: usize) {
    // SAFETY: the caller says it is the box `room` made, given back once.
    let line = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(line, length)) };
    PAGE.with_borrow_mut(|page| {
        if let Some(page) = page {
            page.heard.extend_from_slice(&line);
        }
    });
}

/// Lets the engine do what there is to do now. Answers how many bytes it has said that the page has
/// not taken.
#[unsafe(no_mangle)]
pub extern "C" fn work() -> usize {
    PAGE.with_borrow_mut(|page| {
        let Some(page) = page else { return 0 };
        let Page {
            runtime,
            tasks,
            write,
            read,
            heard,
            said,
        } = page;
        tasks.block_on(runtime, async {
            let mut piece = vec![0_u8; 64 * 1024];
            for _ in 0..TURNS {
                // Both only as far as they go without waiting.
                tokio::select! {
                    biased;
                    Ok(count) = write.write(heard), if !heard.is_empty() => {
                        heard.drain(..count);
                    }
                    () = std::future::ready(()) => {}
                }
                tokio::select! {
                    biased;
                    Ok(count) = read.read(&mut piece) => said.extend_from_slice(&piece[..count]),
                    () = std::future::ready(()) => {}
                }
                tokio::task::yield_now().await;
            }
        });
        said.len()
    })
}

/// Where what the engine said is, for the page to copy. It stays until [`taken`].
#[unsafe(no_mangle)]
pub extern "C" fn say() -> *const u8 {
    PAGE.with_borrow(|page| {
        page.as_ref()
            .map_or(std::ptr::null(), |page| page.said.as_ptr())
    })
}

/// The page has copied what the engine said.
#[unsafe(no_mangle)]
pub extern "C" fn taken() {
    PAGE.with_borrow_mut(|page| {
        if let Some(page) = page {
            page.said.clear();
        }
    });
}
