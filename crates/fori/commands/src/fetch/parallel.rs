use crate::Context;
use fori_core::Result;
use std::{
    ffi::{OsStr, OsString},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};

// Each worker needs its own readers and output buffer. Collect complete batches
// in finish order so staged recursive transfers can publish in that order too.
pub(super) fn remotes<T: Send>(
    ctx: &mut Context<'_>,
    names: &[OsString],
    jobs: usize,
    run: impl Fn(&mut Context<'_>, &OsString) -> Result<T> + Sync,
) -> Result<Vec<(usize, Result<T>)>> {
    if jobs == 1 {
        return Ok(names.iter().enumerate().map(|(i, name)| (i, run(ctx, name))).collect());
    }
    fori_core::trace::parallel(jobs);
    let layout = &ctx.repo.layout;
    let cwd = &ctx.cwd;
    let overrides = &ctx.overrides;
    let git_dir = &ctx.git_dir;
    let optional_locks = ctx.optional_locks;
    let no_replace = ctx.repo.no_replace_objects;
    let next = AtomicUsize::new(0);
    let (send, recv) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..jobs.min(names.len()).min(32) {
            let (send, next, run) = (send.clone(), &next, &run);
            scope.spawn(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(name) = names.get(i) else { break };
                    let mut out = Vec::new();
                    let options = fori_repo::DiscoverOptions {
                        git_dir: Some(&layout.git_dir),
                        worktree: layout.worktree.as_deref(),
                        overrides,
                    };
                    let result = fori_repo::Repository::discover_with(cwd, &options).and_then(|mut repo| {
                        repo.no_replace_objects = no_replace;
                        let mut worker = Context {
                            repo,
                            cwd: cwd.clone(),
                            overrides: overrides.clone(),
                            git_dir: git_dir.clone(),
                            optional_locks,
                            out: &mut out,
                            storage: Default::default(),
                            author_env: None,
                            paging: false,
                        };
                        run(&mut worker, name)
                    });
                    if send.send((i, result, out)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(send);
        recv.into_iter()
            .map(|(i, result, out)| {
                ctx.out.write_all(&out).map_err(crate::output_error)?;
                Ok((i, result))
            })
            .collect()
    })
}

pub(super) fn failure(name: &OsStr, code: u8, parallel: bool) {
    let name = name.to_string_lossy();
    if parallel {
        eprintln!("could not fetch '{name}' (exit code: {code})");
    } else {
        eprintln!("error: could not fetch {name}");
    }
}
