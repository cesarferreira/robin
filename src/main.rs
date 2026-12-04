use anyhow::{Context, Result, anyhow};
use clap::Parser;
use colored::*;
use dialoguer::Confirm;
use std::path::PathBuf;

use robin::{
    CONFIG_FILE, Cli, Commands, RobinConfig, check_environment, command_lines, find_config_path,
    find_makefile_path, interactive_mode, interactive_scripts, list_commands, list_scripts,
    load_env_file, load_makefile_scripts, replace_variables, resolve_task_command,
    run_background_check, run_script_in, script_command, self_update, send_notification,
    show_update_notification, spawn_background_check, split_command_and_args, update_tools,
};

const GITHUB_TEMPLATE_BASE: &str =
    "https://raw.githubusercontent.com/cesarferreira/robin/refs/heads/main/templates";

async fn fetch_template(template_name: &str) -> Result<RobinConfig> {
    let url = format!("{}/{}.json", GITHUB_TEMPLATE_BASE, template_name);
    let response = reqwest::get(&url)
        .await
        .with_context(|| format!("Failed to fetch template from: {}", url))?;

    if !response.status().is_success() {
        return Err(anyhow!("Template '{}' not found", template_name));
    }

    let content = response
        .text()
        .await
        .with_context(|| "Failed to read template content")?;

    let config: RobinConfig =
        serde_json::from_str(&content).with_context(|| "Failed to parse template JSON")?;

    Ok(config)
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    // The detached update-check worker re-invokes this binary; handle it first.
    if matches!(cli.command, Some(Commands::UpdateCheck)) {
        run_background_check().await;
        return Ok(());
    }

    // Refresh the update cache in a detached process (only when stale), run the
    // command, then show any update found by a previous check.
    spawn_background_check();
    let outcome = dispatch(&cli).await;
    if !matches!(cli.command, Some(Commands::SelfUpdate { .. })) {
        show_update_notification();
    }
    outcome
}

async fn dispatch(cli: &Cli) -> Result<()> {
    // Read/edit commands locate the nearest `.robin.json` by walking up from the
    // current directory; `init` always targets the current directory so it never
    // overwrites a parent project's config.
    let config_path = find_config_path();
    let makefile_path = find_makefile_path();

    match &cli.command {
        Some(Commands::Init { template }) => {
            let config_path = PathBuf::from(CONFIG_FILE);
            if config_path.exists() {
                let should_override = Confirm::new()
                    .with_prompt("Config file already exists. Do you want to override it?")
                    .default(false)
                    .interact()?;

                if !should_override {
                    println!("{}", "Operation cancelled.".yellow());
                    return Ok(());
                }
            }

            let config = if let Some(template_name) = template {
                println!("Fetching template '{}'...", template_name);
                match fetch_template(template_name).await {
                    Ok(config) => config,
                    Err(e) => {
                        println!("{} {}", "Error:".red(), e);
                        return Err(e);
                    }
                }
            } else {
                RobinConfig::create_template()
            };

            config.save(&config_path)?;
            println!("{} {}", "Created".green(), config_path.display());
        }

        Some(Commands::Add { name, script }) => {
            // Edit only the local file — never inline included scripts.
            let mut config = if config_path.exists() {
                RobinConfig::load_raw(&config_path)?
            } else {
                RobinConfig::create_template()
            };

            config
                .scripts
                .insert(name.clone(), serde_json::Value::String(script.clone()));
            config.save(&config_path)?;
            println!("{} {}", "Added command:".green(), name);
        }

        Some(Commands::Remove { name }) => {
            let mut config = RobinConfig::load_raw(&config_path)
                .with_context(|| "No .robin.json found. Run 'robin init' first")?;

            if config.scripts.remove(name).is_some() {
                config.save(&config_path)?;
                println!("{} {}", "Removed command:".green(), name);
            } else {
                return Err(anyhow!("Unknown command: {}", name));
            }
        }

        Some(Commands::Rename { from, to }) => {
            let mut config = RobinConfig::load_raw(&config_path)
                .with_context(|| "No .robin.json found. Run 'robin init' first")?;

            config.rename_script(from, to)?;
            config.save(&config_path)?;
            println!(
                "{} {} {} {}",
                "Renamed command:".green(),
                from,
                "→".dimmed(),
                to
            );
        }

        Some(Commands::Migrate) => {
            let config = RobinConfig::load_raw(&config_path)
                .with_context(|| "No .robin.json found. Run 'robin init' first")?;
            let migrated = config.migrated();
            migrated.save(&config_path)?;
            println!(
                "{} {} (added a 'desc' field to each task)",
                "Migrated".green(),
                config_path.display()
            );
        }

        Some(Commands::DoctorUpdate) => {
            let config = RobinConfig::load(&config_path)
                .with_context(|| "No .robin.json found. Run 'robin init' first")?;
            let start_time = std::time::Instant::now();
            let (success, _updated_tools) = update_tools(&config)?;

            if cli.notify {
                let duration = start_time.elapsed();
                let message = if success {
                    format!("Tools updated in {:.1}s", duration.as_secs_f32())
                } else {
                    "Update failed".to_string()
                };
                send_notification("Robin Doctor Update", &message, success)?;
            }
        }

        Some(Commands::SelfUpdate { force }) => {
            self_update(*force).await?;
        }

        Some(Commands::UpdateCheck) => {}

        Some(Commands::Doctor { args }) | Some(Commands::Run(args)) => {
            let doctor = matches!(cli.command, Some(Commands::Doctor { .. }));
            let make_mode = cli.make || args.iter().any(|a| a == "--make");
            let load_config = || {
                RobinConfig::load(&config_path)
                    .with_context(|| "No .robin.json found. Run 'robin init' first")
            };
            let config = (!make_mode).then(load_config).transpose()?;
            let make_scripts;
            let scripts = if let Some(config) = &config {
                &config.scripts
            } else {
                make_scripts = load_makefile_scripts(&makefile_path)?;
                &make_scripts
            };

            let (script_name, var_args) = if doctor {
                ("doctor".to_string(), args.clone())
            } else {
                split_command_and_args(args)
            };

            // Robin flags also work after a task name, alongside task arguments.
            let dry_run = cli.dry_run || var_args.iter().any(|a| a == "--dry-run");
            let notify = cli.notify || var_args.iter().any(|a| a == "--notify");
            let cwd = var_args
                .iter()
                .find_map(|a| a.strip_prefix("--cwd=").map(PathBuf::from))
                .or_else(|| cli.cwd.clone());
            let var_args: Vec<String> = var_args
                .into_iter()
                .filter(|a| {
                    a != "--dry-run" && a != "--notify" && a != "--make" && !a.starts_with("--cwd=")
                })
                .collect();

            if let Some(entry) = scripts.get(&script_name) {
                if !make_mode {
                    load_env_file(&config_path);
                }
                let script = script_command(entry).ok_or_else(|| {
                    anyhow!("Command '{}' has an invalid script definition", script_name)
                })?;
                let resolved = resolve_task_command(script, scripts)?;
                let script_with_vars = replace_variables(&resolved, &var_args)?;

                if dry_run {
                    let where_ = match &cwd {
                        Some(dir) => format!(" (in {})", dir.display()),
                        None => String::new(),
                    };
                    println!(
                        "{}",
                        format!("Would run '{}'{}:", script_name, where_).dimmed()
                    );
                    for line in command_lines(&script_with_vars) {
                        println!("  {}", line);
                    }
                } else {
                    run_script_in(&script_with_vars, notify, cwd.as_deref())?;
                }
            } else if doctor {
                let config = match config {
                    Some(config) => config,
                    None => load_config()?,
                };
                run_builtin_doctor(&config, notify)?;
            } else {
                println!("{} {}", "Unknown command:".red(), script_name);
            }
        }

        None => {
            if cli.make {
                let scripts = load_makefile_scripts(&makefile_path)?;
                if cli.list {
                    list_scripts(&scripts)?;
                } else {
                    interactive_scripts(&scripts)?;
                }
            } else if cli.list {
                list_commands(&config_path)?;
            } else {
                load_env_file(&config_path);
                interactive_mode(&config_path)?;
            }
        }
    }

    Ok(())
}

fn run_builtin_doctor(config: &RobinConfig, notify: bool) -> Result<()> {
    let (success, found, missing, duration) = check_environment(config)?;
    if notify {
        let message = if success {
            format!("All {} tools found ({:.1}s)", found, duration.as_secs_f32())
        } else {
            format!(
                "{} tools found, {} missing ({:.1}s)",
                found,
                missing,
                duration.as_secs_f32()
            )
        };
        send_notification("Robin Doctor", &message, success)?;
    }
    Ok(())
}
