//! Where the dream's unique names come from: the lock marker's token and the journal's run and item ids. The kernel never builds
//! a uuid itself (`check:rust-cli`), so the caller injects the source; the runtime hands over its `Ids`.

use rust_cli_kernel_api::clock::Ids;

/// A source of unique, file-name safe ids (`[a-zA-Z0-9_-]`).
pub trait IdSource: Send + Sync {
    fn next_id(&self) -> String;
}

/// Node's `randomUUID()` is a fresh uuid per call; the kernel's `Ids::execution` is the same thing.
impl<T: Ids + ?Sized> IdSource for T {
    fn next_id(&self) -> String {
        self.execution()
    }
}
