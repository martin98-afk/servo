/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 仅在动画回调内部合并同一进程内的短命令。读回、同步和资源操作都先提交前缀。
use std::cell::{Cell, RefCell};

use super::{
    GenericSender, WebGLCommand, WebGLCommandBacktrace, WebGLContextId, WebGLMsg, WebGLSendResult,
};

const LIMIT: usize = 32;

struct Batch {
    sender: GenericSender<WebGLMsg>,
    context: WebGLContextId,
    commands: Vec<(WebGLCommand, WebGLCommandBacktrace)>,
}

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<Option<Batch>> = const { RefCell::new(None) };
}

fn flush(slot: &mut Option<Batch>) -> WebGLSendResult {
    let Some(mut batch) = slot.take() else {
        return Ok(());
    };
    let msg = if batch.commands.len() == 1 {
        let (command, trace) = batch.commands.pop().unwrap();
        WebGLMsg::WebGLCommand(batch.context, command, trace)
    } else {
        WebGLMsg::CommandBatch(batch.context, batch.commands)
    };
    batch.sender.send(msg)
}

struct Frame(bool);

impl Drop for Frame {
    fn drop(&mut self) {
        ACTIVE.set(self.0);
        if let Err(error) = PENDING.with_borrow_mut(flush) {
            log::warn!("提交 WebGL 动画命令失败 {error}");
        }
    }
}

pub(super) fn animation_frame(f: impl FnOnce()) {
    // 调试回溯可能持有大段字符串，保持原始逐条发送。
    if cfg!(feature = "webgl_backtrace") {
        return f();
    }
    let _frame = Frame(ACTIVE.replace(true));
    f();
}

#[inline]
pub(super) fn send(sender: &GenericSender<WebGLMsg>, msg: WebGLMsg) -> WebGLSendResult {
    if !ACTIVE.get() || !sender.is_local() {
        return sender.send(msg);
    }
    PENDING.with_borrow_mut(|pending| match msg {
        WebGLMsg::WebGLCommand(context, command, trace) if can_defer(&command) => {
            if pending
                .as_ref()
                .is_some_and(|b| b.context != context || !b.sender.same_local_channel(sender))
            {
                flush(pending)?;
            }
            let batch = pending.get_or_insert_with(|| Batch {
                sender: sender.clone(),
                context,
                commands: Vec::with_capacity(LIMIT),
            });
            batch.commands.push((command, trace));
            if batch.commands.len() == LIMIT {
                flush(pending)?;
            }
            Ok(())
        },
        msg => {
            flush(pending)?;
            sender.send(msg)
        },
    })
}

fn can_defer(command: &WebGLCommand) -> bool {
    use WebGLCommand::*;
    match command {
        Uniform1fv(_, v)
        | Uniform2fv(_, v)
        | Uniform3fv(_, v)
        | Uniform4fv(_, v)
        | UniformMatrix2fv(_, v)
        | UniformMatrix3fv(_, v)
        | UniformMatrix4fv(_, v) => v.len() <= 16,
        ActiveTexture(..)
        | BindTexture(..)
        | BindVertexArray(..)
        | UseProgram(..)
        | Uniform1f(..)
        | Uniform2f(..)
        | Uniform3f(..)
        | Uniform4f(..)
        | Uniform1i(..)
        | Uniform2i(..)
        | Uniform3i(..)
        | Uniform4i(..)
        | Enable(..)
        | Disable(..)
        | DepthMask(..)
        | DepthFunc(..)
        | ColorMask(..)
        | ClearColor(..)
        | Clear(..)
        | Scissor(..)
        | SetViewport(..)
        | DrawArrays { .. }
        | DrawElements { .. }
        | DrawArraysInstanced { .. }
        | DrawElementsInstanced { .. } => true,
        _ => false,
    }
}

#[cfg(all(test, not(feature = "webgl_backtrace")))]
mod tests {
    use super::*;
    use crate::webgl::webgl_channel;

    fn command(id: u64, command: WebGLCommand) -> WebGLMsg {
        WebGLMsg::WebGLCommand(WebGLContextId(id), command, WebGLCommandBacktrace {})
    }

    #[test]
    fn flush_before_sync_and_at_exit() {
        let (tx, rx) = webgl_channel().unwrap();
        animation_frame(|| {
            send(&tx, command(1, WebGLCommand::DepthMask(true))).unwrap();
            send(&tx, command(1, WebGLCommand::DepthMask(false))).unwrap();
            assert!(rx.try_recv().is_err());
            send(&tx, command(1, WebGLCommand::Flush)).unwrap();
            let WebGLMsg::CommandBatch(WebGLContextId(1), batch) = rx
                .try_recv()
                .unwrap_or_else(|_| panic!("缺少应当立即送达的命令"))
            else {
                panic!("同步命令前必须先提交绘制命令");
            };
            assert!(matches!(
                batch.as_slice(),
                [
                    (WebGLCommand::DepthMask(true), _),
                    (WebGLCommand::DepthMask(false), _)
                ]
            ));
            assert!(matches!(
                rx.try_recv()
                    .unwrap_or_else(|_| panic!("缺少应当立即送达的命令")),
                WebGLMsg::WebGLCommand(_, WebGLCommand::Flush, _)
            ));
            send(&tx, command(1, WebGLCommand::DepthMask(true))).unwrap();
        });
        assert!(matches!(
            rx.try_recv()
                .unwrap_or_else(|_| panic!("缺少应当立即送达的命令")),
            WebGLMsg::WebGLCommand(_, WebGLCommand::DepthMask(true), _)
        ));
        send(&tx, command(1, WebGLCommand::DepthMask(false))).unwrap();
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn isolate_channels_contexts_and_limit_payload() {
        let (tx, rx) = webgl_channel().unwrap();
        let (other, second) = webgl_channel().unwrap();
        animation_frame(|| {
            send(&other, command(1, WebGLCommand::DepthMask(true))).unwrap();
            send(&tx, command(1, WebGLCommand::DepthMask(true))).unwrap();
            assert!(second.try_recv().is_ok());
            for _ in 0..LIMIT {
                send(&tx, command(2, WebGLCommand::DepthMask(false))).unwrap();
            }
            assert!(matches!(
                rx.try_recv()
                    .unwrap_or_else(|_| panic!("缺少应当立即送达的命令")),
                WebGLMsg::WebGLCommand(WebGLContextId(1), _, _)
            ));
            assert!(
                matches!(rx.try_recv().unwrap_or_else(|_| panic!("缺少应当立即送达的命令")), WebGLMsg::CommandBatch(WebGLContextId(2), batch) if batch.len() == LIMIT)
            );
            send(
                &tx,
                command(2, WebGLCommand::UniformMatrix4fv(0, vec![0.; 32])),
            )
            .unwrap();
            assert!(rx.try_recv().is_ok());
        });
        assert!(rx.try_recv().is_err());
    }
}
