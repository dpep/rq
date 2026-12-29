use std::process::ExitCode;
use tikv_jemalloc_sys as je;

#[global_allocator]
static ALLOC: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

/// jemalloc's options, read at its first allocation; `_RJEM_MALLOC_CONF`
/// overrides them. Freed pages go back to the OS at once, and one arena serves
/// every thread: its defaults hold more memory than the system's (D74).
#[unsafe(export_name = "_rjem_malloc_conf")]
static MALLOC_CONF: Conf = Conf(c"dirty_decay_ms:0,muzzy_decay_ms:0,narenas:1".as_ptr());

/// The `const char *` jemalloc declares the options as.
#[repr(transparent)]
struct Conf(*const std::ffi::c_char);

// SAFETY: it points at a static C string, which nothing writes.
unsafe impl Sync for Conf {}

fn main() -> ExitCode {
    // SAFETY: before any parser exists, so nothing is freed by an allocator
    // that didn't make it; the four are one allocator's.
    unsafe {
        tree_sitter::set_allocator(
            Some(je::malloc),
            Some(je::calloc),
            Some(je::realloc),
            Some(je::free),
        );
    }
    reference_query::cli::run()
}
