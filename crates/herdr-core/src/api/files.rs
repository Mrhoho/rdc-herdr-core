//! The `file.*` calls; what they do is in `crate::files`.
use super::*;
use crate::files;

pub(super) async fn file_read(core: Ctx<'_>, p: FileReadParams) -> Result<FileReadResult, RpcError> {
    let afar = from_afar(core);
    blocking(move || files::read(p, afar)).await
}

pub(super) async fn file_write(core: Ctx<'_>, p: FileWriteParams) -> Result<FileResult, RpcError> {
    let afar = from_afar(core);
    blocking(move || files::write(p, afar)).await
}

pub(super) async fn file_edit(core: Ctx<'_>, p: FileEditParams) -> Result<FileResult, RpcError> {
    let afar = from_afar(core);
    blocking(move || files::edit(p, afar)).await
}

pub(super) async fn file_list(core: Ctx<'_>, p: FileListParams) -> Result<FileListResult, RpcError> {
    files::list(p, from_afar(core)).await
}

pub(super) async fn file_resolve(core: Ctx<'_>, p: FileResolveParams) -> Result<FileResolveResult, RpcError> {
    let terminal = match &p.terminal {
        Some(address) => {
            let t = record(core, resolve(core, address)?)?;
            let pid = t.pid.filter(|_| t.is_live());
            let front = t.foreground.as_ref().map(|f| f.pid).filter(|_| t.is_live());
            let cwd = t.foreground.map(|f| f.cwd).filter(|c| !c.is_empty()).or(t.last_cwd).unwrap_or(t.cwd);
            Some(files::Terminal { cwd, front, pid })
        }
        None => None,
    };
    files::resolve(p, terminal, from_afar(core)).await
}

pub(super) async fn file_stream(core: Ctx<'_>, p: FileStreamParams) -> Result<FileStreamResult, RpcError> {
    files::stream(core, core.conn, p, from_afar(core)).await
}

#[cfg(feature = "nearshell")]
pub(super) async fn git_status(core: Ctx<'_>, p: GitStatusParams) -> Result<GitStatusResult, RpcError> {
    crate::git::status(core, p, from_afar(core)).await
}

#[cfg(feature = "nearshell")]
pub(super) async fn git_diff(core: Ctx<'_>, p: GitDiffParams) -> Result<GitDiffResult, RpcError> {
    crate::git::diff(core, p, from_afar(core)).await
}
