//! `nifelheim serve`: the local gateway (ADR 0014) and the MCP server (ADR 0015) over one core.
//!
//! The process holds the exclusive lock of the data directory. REST is off unless `--rest` is
//! given and binds loopback only; every request needs the token and counts against a
//! per-process rate limit (`--rate-limit`, `--rate-burst`; health excepted). `--rotate-token`
//! replaces the token file and exits; a running server reads the token at start only.
//! `gateway.json` lets other
//! `nifelheim` processes find the running gateway; it is removed on exit. Nothing is written to
//! stdout in `--mcp-stdio` mode except the protocol.

use std::{net::SocketAddr, path::PathBuf};

use nifelheim_api::{
    AsrConfig, Service, ServiceOptions,
    auth::{Token, TokenSource, validate_bind},
    gateway::{self, GatewayInfo, TOKEN_FILE},
    limit::RateLimit,
    rest::{self, Guard},
};
use serde_json::json;

use crate::{
    cli::ServeArgs,
    ctx::{Ctx, check_user_path},
    error::CliError,
};

/// Said on stderr after `--rotate-token` (stdout stays the result).
const ROTATE_WARNING: &str = "warning: a running server accepts the new token only after a restart; until then the old token stays valid";

/// Said at start when the rate limit is switched off.
const RATE_LIMIT_OFF_WARNING: &str = "warning: --rate-limit 0 switches the rate limit off; every request with a valid token is served";

fn api_error(e: nifelheim_api::ApiError) -> CliError {
    CliError::invalid(e.message).with_hint(&format!("code {}", e.code))
}

fn asr_config(args: &ServeArgs) -> Result<Option<AsrConfig>, CliError> {
    if let Some(file) = &args.asr_fake {
        check_user_path(file, "asr fake file")?;
        let bytes =
            std::fs::read(file).map_err(|_| CliError::invalid("asr fake file: unreadable"))?;
        let map = serde_json::from_slice(&bytes)
            .map_err(|_| CliError::invalid("asr fake file: invalid"))?;
        return Ok(Some(AsrConfig::Fake(map)));
    }
    let Some(model) = &args.asr_model else {
        return Ok(None);
    };
    check_user_path(model, "asr model")?;
    check_user_path(&args.asr_binary, "asr binary")?;
    Ok(Some(AsrConfig::Whisper {
        binary: args.asr_binary.clone(),
        model: model.clone(),
    }))
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

pub async fn run(ctx: &Ctx, args: ServeArgs) -> Result<(), CliError> {
    let token_path: PathBuf = match &args.token_file {
        Some(p) => {
            check_user_path(p, "token file")?;
            std::path::absolute(p).map_err(|_| CliError::invalid("token file: invalid path"))?
        }
        None => ctx.data_dir.join(TOKEN_FILE),
    };
    if args.rotate_token {
        // No core, no lock: only the file changes. The token itself is never printed.
        Token::rotate(&token_path).map_err(api_error)?;
        let name = token_path.file_name().and_then(|f| f.to_str());
        eprintln!("{ROTATE_WARNING}");
        if ctx.json {
            println!(
                "{}",
                json!({"ok": true, "rotated": true, "token_file": name})
            );
        } else {
            println!("token rotated in {}", name.unwrap_or(TOKEN_FILE));
        }
        return Ok(());
    }
    // Refuse a bad address before the core and its lock are touched.
    let addr: SocketAddr = args
        .bind
        .parse()
        .map_err(|_| CliError::invalid("--bind: expected an address like 127.0.0.1:7878"))?;
    validate_bind(addr).map_err(api_error)?;
    let mut roots = Vec::new();
    for r in &args.allow_roots {
        check_user_path(r, "allowed root")?;
        roots.push(r.clone());
    }
    let options = ServiceOptions {
        allowed_roots: roots,
        asr: asr_config(&args)?,
        project_name: None,
    };
    if args.rest && args.token_file.is_some() && token_path != ctx.data_dir.join(TOKEN_FILE) {
        // A client finds the token through `gateway.json`, which names the default file.
        eprintln!("note: other nifelheim processes read the token from the default file only");
    }

    let session = ctx.open_with(args.engine, None).await?;
    let service = Service::new(session.core.clone(), options).map_err(api_error)?;

    let result = serve(ctx, &args, addr, &token_path, service).await;
    gateway::remove(&ctx.data_dir);
    session.shutdown().await;
    result
}

async fn serve(
    ctx: &Ctx,
    args: &ServeArgs,
    addr: SocketAddr,
    token_path: &std::path::Path,
    service: Service<crate::engine::AnyEngine>,
) -> Result<(), CliError> {
    let rest_task = if args.rest {
        let (token, source) = Token::load_or_create_checked(token_path).map_err(api_error)?;
        if source == TokenSource::Rotated {
            eprintln!(
                "warning: the token file was readable by others; permissions set to 0600 and the token replaced (clients must read the new token)"
            );
        }
        let listener = rest::bind(addr).await.map_err(api_error)?;
        let local = listener
            .local_addr()
            .map_err(|_| CliError::failure("bind_failed", "the address cannot be bound"))?;
        let limit = if args.rate_limit == 0 {
            eprintln!("{RATE_LIMIT_OFF_WARNING}");
            None
        } else {
            Some(RateLimit::new(args.rate_limit, args.rate_burst).map_err(api_error)?)
        };
        let guard = Guard::new(token, local)
            .map_err(api_error)?
            .with_rate_limit(limit);
        let mut app = rest::routes(service.clone());
        if args.mcp_http {
            app = app.nest_service(
                "/mcp",
                nifelheim_mcp::http_service(service.clone(), local.port()),
            );
        }
        let app = rest::protect(app, guard);
        let url = format!("http://{local}");
        gateway::write(&ctx.data_dir, &GatewayInfo::new(url.clone())).map_err(api_error)?;
        if ctx.json && !args.mcp_stdio {
            println!(
                "{}",
                json!({"ok": true, "url": url, "mcp_http": args.mcp_http, "token_file": token_path.file_name().and_then(|f| f.to_str())})
            );
        } else {
            eprintln!(
                "listening on {url} (token file {})",
                token_path
                    .file_name()
                    .and_then(|f| f.to_str())
                    .unwrap_or(TOKEN_FILE)
            );
        }
        Some(tokio::spawn(rest::serve(listener, app, shutdown_signal())))
    } else {
        None
    };

    let stdio = args.mcp_stdio;
    let stdio_task = stdio.then(|| tokio::spawn(nifelheim_mcp::serve_stdio(service)));

    // Ends when the signal arrives (REST), or when the MCP client leaves (stdio only).
    let outcome = match (rest_task, stdio_task) {
        (Some(rest), Some(mut stdio)) => {
            tokio::select! {
                r = rest => r.ok().transpose().map_err(|_| ()),
                _ = &mut stdio => Ok(Some(())),
                _ = shutdown_signal() => Ok(Some(())),
            }
        }
        (Some(rest), None) => rest.await.ok().transpose().map_err(|_| ()),
        (None, Some(stdio)) => {
            tokio::select! {
                r = stdio => r.ok().transpose().map_err(|_| ()),
                _ = shutdown_signal() => Ok(Some(())),
            }
        }
        (None, None) => Ok(None),
    };
    outcome.map_err(|()| CliError::failure("serve_failed", "the server stopped with an error"))?;
    Ok(())
}
