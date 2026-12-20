use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use tokio::sync::watch;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use private_photos_api::build_app_state;
use private_photos_api::config::AppConfig;
use private_photos_api::db::{connect_existing_pool, Database};
use private_photos_api::peer::TailscaleLocalApiResolver;
use private_photos_api::recovery::{
    export_recovery_set_from_pool, restore_from_recovery_set, scrub_storage, RestoreOptions,
};
use private_photos_api::routes::build_router;
use private_photos_api::server::BoundTlsServer;
use private_photos_api::storage::AdmissionManager;

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("serve") => run_serve().await,
        Some("check-config") => run_check_config(),
        Some("scrub") => run_scrub().await,
        Some("export-backup") => run_export_backup(&args[1..]).await,
        Some("restore") => run_restore(&args[1..]).await,
        Some(_) => {
            error!(event = "cli_invalid_command");
            ExitCode::FAILURE
        }
    }
}

async fn run_serve() -> ExitCode {
    let config = match AppConfig::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            error!(event = "startup_config_error", reason = %err);
            return ExitCode::FAILURE;
        }
    };

    let resolver = Arc::new(TailscaleLocalApiResolver::new(
        config.tailscaled_socket_path.clone(),
    ));

    let state = match build_app_state(config, resolver).await {
        Ok(st) => st,
        Err(err) => {
            error!(event = "startup_db_error", reason = %err);
            return ExitCode::FAILURE;
        }
    };

    let router = build_router(state.clone());
    let server = match BoundTlsServer::bind(state, router).await {
        Ok(srv) => srv,
        Err(err) => {
            error!(event = "startup_bind_error", reason = %err);
            return ExitCode::FAILURE;
        }
    };

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        info!(event = "shutdown_signal_received");
        let _ = shutdown_tx.send(true);
    });

    server.serve(shutdown_rx).await;
    info!(event = "server_stopped");
    ExitCode::SUCCESS
}

fn run_check_config() -> ExitCode {
    match AppConfig::from_env() {
        Ok(cfg) => {
            info!(
                event = "config_valid",
                bind_count = cfg.bind_addrs.len(),
                has_web_dist = cfg.web_dist_dir.is_some()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            error!(event = "config_invalid", reason = %err);
            ExitCode::FAILURE
        }
    }
}

async fn run_scrub() -> ExitCode {
    let config = match AppConfig::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            error!(event = "scrub_config_error", reason = %err);
            return ExitCode::FAILURE;
        }
    };
    let db = match Database::open_and_migrate(&config).await {
        Ok(d) => d,
        Err(err) => {
            error!(event = "scrub_db_error", reason = %err);
            return ExitCode::FAILURE;
        }
    };
    let admission = AdmissionManager::new(0);
    let report = match scrub_storage(&db, &config.objects_dir, &admission).await {
        Ok(r) => r,
        Err(err) => {
            error!(event = "scrub_failed", reason = %err);
            db.close().await;
            return ExitCode::FAILURE;
        }
    };
    db.close().await;

    info!(
        event = "scrub_complete",
        checked_images = report.checked_images,
        verified_ok = report.verified_ok,
        corrupted = report.corrupted,
        missing = report.missing
    );
    if report.corrupted > 0 || report.missing > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

async fn run_export_backup(args: &[String]) -> ExitCode {
    let Some(dest_dir) = parse_flag_value(args, "--dest") else {
        error!(event = "export_missing_dest");
        return ExitCode::FAILURE;
    };
    let config = match AppConfig::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            error!(event = "export_config_error", reason = %err);
            return ExitCode::FAILURE;
        }
    };
    let pool = match connect_existing_pool(&config.db_path).await {
        Ok(p) => p,
        Err(err) => {
            error!(event = "export_db_error", reason = %err);
            return ExitCode::FAILURE;
        }
    };
    let res = export_recovery_set_from_pool(&config, &pool, &PathBuf::from(dest_dir)).await;
    pool.close().await;
    match res {
        Ok(summary) => {
            info!(
                event = "export_complete",
                object_count = summary.object_count,
                total_original_bytes = summary.total_original_bytes,
                db_sha256 = %summary.db_sha256,
                manifest_sha256 = %summary.manifest_sha256,
                recovery_epoch = %summary.recovery_epoch
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            error!(event = "export_failed", reason = %err);
            ExitCode::FAILURE
        }
    }
}

async fn run_restore(args: &[String]) -> ExitCode {
    let (Some(from_dir), Some(into_dir)) = (
        parse_flag_value(args, "--from"),
        parse_flag_value(args, "--into"),
    ) else {
        error!(event = "restore_missing_args");
        return ExitCode::FAILURE;
    };
    let revoke_all_devices = args.iter().any(|a| a == "--revoke-all-devices");
    let open_intake = args.iter().any(|a| a == "--open-intake");

    match restore_from_recovery_set(
        &PathBuf::from(from_dir),
        &PathBuf::from(into_dir),
        RestoreOptions {
            revoke_all_devices,
            open_intake,
        },
    )
    .await
    {
        Ok(summary) => {
            info!(
                event = "restore_complete",
                restored_images = summary.restored_images,
                restored_bytes = summary.restored_bytes,
                revoked_devices = summary.revoked_devices,
                previous_recovery_epoch = %summary.previous_recovery_epoch,
                new_recovery_epoch = %summary.new_recovery_epoch,
                accepting_writes = summary.accepting_writes
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            error!(event = "restore_failed", reason = %err);
            ExitCode::FAILURE
        }
    }
}

fn parse_flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
}
