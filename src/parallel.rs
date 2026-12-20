//! Splitting work across threads. `wasm32` targets have no threads, so there
//! every chunk runs in turn on the calling thread.

/// How many threads are worth using: the machine's available parallelism.
pub fn thread_count() -> usize {
    #[cfg(target_family = "wasm")]
    {
        1
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    }
}

/// Call `f(chunk_index, chunk)` for every `chunk_len`-long chunk of `data`
/// (the last one may be shorter), each chunk on its own scoped thread.
pub fn for_each_chunk<T: Send>(
    data: &mut [T],
    chunk_len: usize,
    f: impl Fn(usize, &mut [T]) + Sync,
) {
    let chunk_len = chunk_len.max(1);
    if cfg!(target_family = "wasm") || data.len() <= chunk_len {
        for (index, chunk) in data.chunks_mut(chunk_len).enumerate() {
            f(index, chunk);
        }
        return;
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let f = &f;
        std::thread::scope(|scope| {
            for (index, chunk) in data.chunks_mut(chunk_len).enumerate() {
                scope.spawn(move || f(index, chunk));
            }
        });
    }
}
