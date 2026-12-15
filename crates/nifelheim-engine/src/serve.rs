//! Worker side of the line protocol: serves any [`Engine`] over an async reader/writer pair,
//! typically the process's stdin/stdout. This is the counterpart of `ProcessEngine`.
//!
//! Requests are answered in arrival order except `generate`, which runs in a task so that a
//! `cancel` line can reach the engine while it is generating. Closing the input ends the loop.
//! The handshake answers with the host's version, capped to the supported range.

use std::{sync::Arc, time::Duration};

use nifelheim_domain::ErrorClass;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::mpsc,
    task::JoinSet,
    time::Instant,
};

use crate::{
    CancellationToken, Engine, EngineError, GenerateRequest, HostMessage, MAX_LINE_BYTES,
    MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, WorkerMessage, decode_line, encode_line,
};

/// A `generate` request waits this long for a `cancel` that was sent right behind it, so a
/// request that is cancelled at once never starts (host and worker are separate processes).
const START_GRACE: Duration = Duration::from_millis(5);

enum Input {
    Line(String),
    Invalid,
}

fn error_message(id: Option<u64>, e: &EngineError) -> WorkerMessage {
    WorkerMessage::Error {
        id,
        class: e.class(),
        code: e.code().to_owned(),
    }
}

fn ack(id: u64, res: Result<(), EngineError>) -> WorkerMessage {
    match res {
        Ok(()) => WorkerMessage::Result { id, output: None },
        Err(e) => error_message(Some(id), &e),
    }
}

/// Reads protocol lines into a channel, so the serve loop never cancels a half-finished read.
/// Oversized or non-UTF-8 lines are reported as `Invalid`; the channel closes at EOF.
async fn read_lines<R: AsyncRead + Unpin>(input: R, tx: mpsc::UnboundedSender<Input>) {
    let mut reader = BufReader::new(input);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let mut too_long = false;
        loop {
            let limit = (MAX_LINE_BYTES + 2).saturating_sub(buf.len()) as u64;
            let n = match tokio::io::AsyncReadExt::take(&mut reader, limit)
                .read_until(b'\n', &mut buf)
                .await
            {
                Ok(n) => n,
                Err(_) => return,
            };
            if buf.last() == Some(&b'\n') {
                break;
            }
            if n == 0 {
                return;
            }
            if buf.len() > MAX_LINE_BYTES {
                // Skip the rest of the oversized line without keeping it.
                too_long = true;
                buf.clear();
                let mut sink = Vec::new();
                loop {
                    sink.clear();
                    match reader.read_until(b'\n', &mut sink).await {
                        Ok(0) | Err(_) => return,
                        Ok(_) if sink.last() == Some(&b'\n') => break,
                        Ok(_) => {}
                    }
                }
                break;
            }
        }
        let msg = match (too_long, std::str::from_utf8(&buf)) {
            (false, Ok(text)) => Input::Line(text.trim_end_matches(['\r', '\n']).to_owned()),
            _ => Input::Invalid,
        };
        if tx.send(msg).is_err() {
            return;
        }
    }
}

fn spawn_generate<E: Engine + 'static>(
    tasks: &mut JoinSet<()>,
    engine: &Arc<E>,
    tx: &mpsc::UnboundedSender<WorkerMessage>,
    id: u64,
    request: GenerateRequest,
) {
    let engine = Arc::clone(engine);
    let tx = tx.clone();
    tasks.spawn(async move {
        let (ptx, mut prx) = mpsc::unbounded_channel();
        let forward = async {
            while let Some(progress) = prx.recv().await {
                let _ = tx.send(WorkerMessage::Progress { id, progress });
            }
        };
        let (res, ()) = tokio::join!(
            engine.generate(request, CancellationToken::new(), Some(ptx)),
            forward
        );
        let reply = match res {
            Ok(output) => WorkerMessage::Result {
                id,
                output: Some(output),
            },
            Err(e) => error_message(Some(id), &e),
        };
        let _ = tx.send(reply);
    });
}

/// Serves `engine` until `input` is closed. `worker_name` is announced in the handshake.
///
/// Malformed or oversized lines yield an error message without id and are otherwise ignored;
/// the error never echoes the input (NFR-08). I/O failures on the output end the loop.
pub async fn serve<E, R, W>(
    engine: Arc<E>,
    worker_name: &str,
    input: R,
    mut output: W,
) -> Result<(), EngineError>
where
    E: Engine + 'static,
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<WorkerMessage>();
    let (line_tx, mut lines) = mpsc::unbounded_channel();
    let reader = tokio::spawn(read_lines(input, line_tx));
    let mut tasks = JoinSet::new();
    let mut pending: Option<(Instant, u64, GenerateRequest)> = None;
    let result = loop {
        let grace = pending.as_ref().map(|(at, ..)| *at);
        let input = tokio::select! {
            out = rx.recv() => {
                if let Some(out) = out
                    && let Err(e) = write(&mut output, &out).await
                {
                    break Err(e);
                }
                continue;
            }
            () = async { tokio::time::sleep_until(grace.expect("guarded")).await }, if grace.is_some() => {
                if let Some((_, id, request)) = pending.take() {
                    spawn_generate(&mut tasks, &engine, &tx, id, request);
                }
                continue;
            }
            input = lines.recv() => input,
        };
        let Some(input) = input else {
            break Ok(());
        };
        let msg = match input {
            Input::Line(l) if l.trim().is_empty() => continue,
            Input::Line(l) => decode_line::<HostMessage>(&l).ok(),
            Input::Invalid => None,
        };
        let Some(msg) = msg else {
            let e = EngineError::new(ErrorClass::InvalidInput, "protocol_violation");
            if let Err(e) = write(&mut output, &error_message(None, &e)).await {
                break Err(e);
            }
            continue;
        };
        // Everything except a cancel of the waiting request starts that request first.
        if let Some((_, id, request)) = pending.take() {
            match &msg {
                HostMessage::Cancel { job_id, .. } if *job_id == request.job_id => {
                    let e = EngineError::new(ErrorClass::Cancelled, "cancelled");
                    let _ = tx.send(error_message(Some(id), &e));
                    continue;
                }
                _ => spawn_generate(&mut tasks, &engine, &tx, id, request),
            }
        }
        let reply = match msg {
            HostMessage::Hello { protocol_version } => Some(WorkerMessage::Hello {
                protocol_version: protocol_version.clamp(MIN_PROTOCOL_VERSION, PROTOCOL_VERSION),
                worker: worker_name.to_owned(),
                capabilities: engine.capabilities(),
            }),
            // `model_dir` is only meaningful to workers that own a model source; an `Engine`
            // has no such parameter, so it is ignored here.
            HostMessage::Load { id, model, .. } => Some(ack(id, engine.load(&model).await)),
            HostMessage::Unload { id, model } => Some(ack(id, engine.unload(&model).await)),
            HostMessage::Health { id } => Some(match engine.health().await {
                Ok(report) => WorkerMessage::Health { id, report },
                Err(e) => error_message(Some(id), &e),
            }),
            HostMessage::Cancel { job_id, .. } => {
                // No reply channel in the protocol; the generate reply tells the outcome.
                let _ = engine.cancel(job_id).await;
                None
            }
            HostMessage::Generate { id, request } => {
                pending = Some((Instant::now() + START_GRACE, id, request));
                None
            }
        };
        if let Some(reply) = reply
            && let Err(e) = write(&mut output, &reply).await
        {
            break Err(e);
        }
    };
    reader.abort();
    result?;
    // Input closed: let running generations finish and flush their replies.
    if let Some((_, id, request)) = pending.take() {
        spawn_generate(&mut tasks, &engine, &tx, id, request);
    }
    drop(tx);
    while tasks.join_next().await.is_some() {}
    while let Some(out) = rx.recv().await {
        write(&mut output, &out).await?;
    }
    Ok(())
}

async fn write<W: AsyncWrite + Unpin>(
    output: &mut W,
    msg: &WorkerMessage,
) -> Result<(), EngineError> {
    let mut line = encode_line(msg)
        .map_err(|_| EngineError::new(ErrorClass::WorkerFailure, "encode_failed"))?;
    line.push('\n');
    let io = |_| EngineError::new(ErrorClass::WorkerFailure, "worker_io_failed");
    output.write_all(line.as_bytes()).await.map_err(io)?;
    output.flush().await.map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn handshake_answers_with_the_negotiated_version() {
        let (mut host, worker_side) = tokio::io::duplex(4096);
        let (wr, ww) = tokio::io::split(worker_side);
        let task = tokio::spawn(serve(Arc::new(crate::MockEngine::default()), "t", wr, ww));
        let mut lines = BufReader::new(&mut host);
        let mut versions = Vec::new();
        for host_version in [1u32, 2, 99] {
            let line = format!("{{\"type\":\"hello\",\"protocol_version\":{host_version}}}\n");
            lines.get_mut().write_all(line.as_bytes()).await.unwrap();
            let mut reply = String::new();
            lines.read_line(&mut reply).await.unwrap();
            match decode_line::<WorkerMessage>(reply.trim_end()).unwrap() {
                WorkerMessage::Hello {
                    protocol_version, ..
                } => versions.push(protocol_version),
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(versions, [1, 2, PROTOCOL_VERSION]);
        drop(lines);
        host.shutdown().await.unwrap();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn malformed_line_gets_error_without_echo() {
        let (mut host, worker_side) = tokio::io::duplex(4096);
        let (wr, ww) = tokio::io::split(worker_side);
        let task = tokio::spawn(serve(Arc::new(crate::MockEngine::default()), "t", wr, ww));
        host.write_all(b"secret-user-text-not-json\n")
            .await
            .unwrap();
        let mut reply = String::new();
        BufReader::new(&mut host)
            .read_line(&mut reply)
            .await
            .unwrap();
        assert!(reply.contains("protocol_violation"));
        assert!(!reply.contains("secret-user-text"));
        host.shutdown().await.unwrap();
        task.await.unwrap().unwrap();
    }
}
