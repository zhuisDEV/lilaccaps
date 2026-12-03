use anyhow::Result;

use crate::cli::DoctorArgs;
use crate::config::load_config;
use crate::runtime::{
    collect_doctor_report_for_config, detect_runtime_health, fix_dependencies_with_brew,
};

pub fn run(args: DoctorArgs) -> Result<()> {
    let loaded = load_config(args.config_path)?;
    let mut report = collect_doctor_report_for_config(&loaded.config);
    let mut fixed_packages = Vec::new();

    if args.fix && !report.brew_packages.is_empty() {
        fixed_packages = fix_dependencies_with_brew(&report)?;
        report = collect_doctor_report_for_config(&loaded.config);
    }

    let runtime_health = detect_runtime_health(&loaded.paths, &loaded.config, &report);

    println!("command = doctor");
    println!("fix_requested = {}", args.fix);
    println!(
        "fixed_packages = {}",
        if fixed_packages.is_empty() {
            "none".to_string()
        } else {
            fixed_packages.join(", ")
        }
    );
    println!(
        "missing_commands = {}",
        if report.missing_commands.is_empty() {
            "none".to_string()
        } else {
            report.missing_commands.join(", ")
        }
    );
    println!(
        "brew_packages = {}",
        if report.brew_packages.is_empty() {
            "none".to_string()
        } else {
            report.brew_packages.join(", ")
        }
    );
    println!("can_fix_with_brew = {}", report.can_fix_with_brew);
    println!("healthy = {}", runtime_health.healthy);
    println!("build_ready = {}", runtime_health.build_ready);
    println!(
        "transcription_engine_ready = {}",
        runtime_health.transcription_engine_ready
    );
    println!("cleanup_enabled = {}", runtime_health.cleanup_enabled);
    println!("cleanup_ready = {}", runtime_health.cleanup_ready);
    println!(
        "source_review_ready = {}",
        runtime_health.source_review_ready
    );
    println!("translation_ready = {}", runtime_health.translation_ready);
    println!("render_ready = {}", runtime_health.render_ready);
    println!(
        "translated_workflow_ready = {}",
        runtime_health.translated_workflow_ready
    );
    println!("caption_model_access_verified = false");
    println!(
        "source_review.command = {}",
        loaded.config.transcribe.cleanup.command
    );
    println!(
        "source_review.codex_home = {}",
        loaded
            .config
            .transcribe
            .cleanup
            .codex_home
            .as_deref()
            .map(|home| home.display().to_string())
            .unwrap_or_else(|| "inherited/default".to_string())
    );
    println!("translation.command = {}", loaded.config.translate.command);
    println!(
        "translation.codex_home = {}",
        loaded
            .config
            .translate
            .codex_home
            .as_deref()
            .map(|home| home.display().to_string())
            .unwrap_or_else(|| "inherited/default".to_string())
    );
    println!(
        "fallback_renderer_ready = {}",
        runtime_health.fallback_renderer_ready
    );
    println!(
        "advisories = {}",
        if report.advisories.is_empty() {
            "none".to_string()
        } else {
            report.advisories.join(" | ")
        }
    );

    for status in report.statuses {
        println!(
            "dependency.{} = {}",
            status.dependency.name,
            if status.healthy {
                "ok"
            } else if status.available {
                "unhealthy"
            } else {
                "missing"
            }
        );
        println!(
            "dependency.{}.path = {}",
            status.dependency.name,
            status
                .path
                .as_deref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "unavailable".to_string())
        );
        println!(
            "dependency.{}.version = {}",
            status.dependency.name,
            status.version.as_deref().unwrap_or("unavailable")
        );
        println!(
            "dependency.{}.error = {}",
            status.dependency.name,
            status.error.as_deref().unwrap_or("none")
        );
    }

    Ok(())
}
