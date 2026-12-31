mod auth;
mod authlib;
mod bbsmc;
mod blocktextures;
mod appupdate;
mod cleanup;
mod commands;
mod config;
mod crash;
mod curseforge;
mod download;
mod diskusage;
mod ftb;

mod dropzone;
mod favorites;
mod feedback;
mod forge_native;
mod gameopts;
mod hall;
mod hmclimport;
mod http;
mod imagecache;
mod install;
mod instance;
mod java;
mod lan;
mod lang;
mod launcher_layout;
mod launcherimport;
mod launch;
mod linkdl;
mod littleskin;
mod mirror;
mod mmcimport;
mod mcmod;
mod modcheck;
mod modpack;
mod modmeta;
mod moddeps;
mod modrinth;
mod models;
mod news;
mod pclimport;
mod ping;
mod preflight;
mod probes;
mod profile;
mod projectdetail;
mod repair;
mod sakurafrp;
mod saves;
mod schematics;
mod server;
mod serverplugins;
mod skins;
mod sources;
mod stats;
mod support;
mod system;
mod terracotta;
mod torrent;
mod translate;
mod update;
mod vibrancy;
mod world_edit;
mod xyebbs;
mod ziputil;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::Manager;

pub struct AppState {
    pub config: Mutex<config::Config>,
    pub client: reqwest::Client,
    /// 正在跑的任务：job id → 进度对象，允许同时存在多个下载任务
    pub progress: Mutex<HashMap<String, Arc<download::ProgressState>>>,
    pub manifest: Mutex<Option<models::VersionManifest>>,
    pub accounts: Mutex<Vec<auth::Account>>,
    /// 第三方登录时等待用户选择角色的临时会话
    pub authlib_pending: Mutex<Option<authlib::PendingLogin>>,
}

impl AppState {
    pub fn register_job(&self, progress: &Arc<download::ProgressState>) {
        if let Ok(mut map) = self.progress.lock() {
            map.insert(progress.job.clone(), progress.clone());
        }
    }

    pub fn unregister_job(&self, job: &str) {
        if let Ok(mut map) = self.progress.lock() {
            map.remove(job);
        }
    }

    pub fn job(&self, job: &str) -> Option<Arc<download::ProgressState>> {
        self.progress.lock().ok()?.get(job).cloned()
    }

    pub fn active_jobs(&self) -> Vec<Arc<download::ProgressState>> {
        self.progress
            .lock()
            .map(|map| {
                map.values()
                    .filter(|state| state.active.load(std::sync::atomic::Ordering::Relaxed))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

pub fn run() {
    // 清理上次便携更新的备份；旧进程退出后才能删掉，失败留给下次
    if config::is_portable() {
        if let Ok(current) = std::env::current_exe() {
            let _ = std::fs::remove_file(current.with_extension("exe.old"));
        }
    }
    let cfg = config::load();
    // 恢复上次的下载限速设置
    download::set_speed_limit(cfg.speed_limit as u64 * 1024 * 1024);
    // 分来源下载偏好（元数据 / 文件 / Modrinth / CurseForge）
    sources::apply(&cfg);
    // 全局并发额度：所有并行任务共享，避免多任务叠加打爆源站
    download::set_concurrency_limit(cfg.concurrency as usize);
    // 单文件分段连接数（与设置里的「最大分块连接」一致）
    download::set_segment_limit(cfg.link_segments as usize);
    // WebView2 启动参数：写入窗口配置，在建窗前生效。
    // 指定后 wry 不再追加默认参数，所以这里要带上它原来的两项
    let browser_args = if cfg.low_memory {
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required --js-flags=--max-old-space-size=192 --enable-low-end-device-mode"
    } else {
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required --js-flags=--max-old-space-size=384"
    };
    let accounts = auth::load_accounts();
    lan::start();
    // 记录启动次数：关于页的赞助提示按次数温和出现，不影响任何功能
    support::record_launch();

    // 背景图与毛玻璃互斥：启动时提前算好是否需要恢复毛玻璃
    let startup_vibrancy = cfg.window_vibrancy && !cfg.low_memory && !cfg.has_background();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            let window = app.get_webview_window("main");
            // 按配置恢复毛玻璃；背景图与毛玻璃互斥，失败静默跳过，设置页开关可以重试
            if startup_vibrancy {
                if let Some(window) = &window {
                    if let Err(e) = vibrancy::enable(window) {
                        eprintln!("vibrancy: {e}");
                    }
                }
            }
            // 记住窗口大小：启动时恢复，关闭时保存。用逻辑像素，随 DPI 缩放一致
            if let Some(window) = window {
                if cfg.remember_window && cfg.launcher_window_w >= 400 && cfg.launcher_window_h >= 300 {
                    let _ = window.set_size(tauri::LogicalSize::new(
                        cfg.launcher_window_w,
                        cfg.launcher_window_h,
                    ));
                }
                let saver = window.clone();
                window.on_window_event(move |event| {
                    if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                        // 最大化/全屏时尺寸不代表用户想要的窗口大小，保留上一次的值
                        if saver.is_maximized().unwrap_or(false) || saver.is_fullscreen().unwrap_or(false) {
                            return;
                        }
                        let mut cfg = config::load();
                        if cfg.remember_window {
                            if let Ok(size) = saver.inner_size() {
                                let scale = saver.scale_factor().unwrap_or(1.0);
                                cfg.launcher_window_w = (size.width as f64 / scale).round() as u32;
                                cfg.launcher_window_h = (size.height as f64 / scale).round() as u32;
                                let _ = config::save(&cfg);
                            }
                        }
                    }
                });
            }
            // 崩溃规则：先读本地缓存，再后台拉取最新；失败时保留内置规则
            crash::load_cached_rules();
            let rules_client = http::client();
            tauri::async_runtime::spawn(async move {
                let _ = crash::refresh_rules(&rules_client).await;
            });
            Ok(())
        })
        .manage(AppState {
            config: Mutex::new(cfg),
            client: http::client(),
            progress: Mutex::new(HashMap::new()),
            manifest: Mutex::new(None),
            accounts: Mutex::new(accounts),
            authlib_pending: Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::system_memory,
            commands::optimize_memory,
            commands::news_feed,
            commands::news_article,
            commands::save_config,
            commands::export_settings,
            commands::import_settings,
            commands::clean_junk,
            commands::disk_usage,
            commands::app_version,
            commands::app_portable,
            commands::pcl_import_preview,
            commands::pcl_import_apply,
            commands::launcher_import_default,
            commands::launcher_import_preview,
            commands::launcher_import_apply,
            commands::hmcl_import_preview,
            commands::hmcl_import_apply,
            commands::update_check,
            commands::update_download,
            commands::update_install,
            commands::portable_update_install,
            commands::open_folder,
            commands::cf_categories,
            favorites::favorites_list,
            favorites::favorites_toggle,
            commands::modrinth_categories,
            commands::reveal_file,
            commands::game_dirs,
            commands::game_dir_version_counts,
            commands::add_game_dir,
            commands::switch_game_dir,
            commands::remove_game_dir,
            commands::fetch_versions,
            commands::installed_versions,
            commands::install_version,
            commands::cancel_install,
            commands::pause_job,
            commands::resume_job,
            commands::active_jobs,
            commands::loader_options,
            commands::loader_versions,
            commands::install_loader,
            commands::install_profile_archive,
            commands::mmc_inspect,
            commands::mmc_import,
            commands::support_state,
            commands::support_dismiss,
            commands::support_confirm,
            commands::sponsors_list,
            commands::crash_rule_ignored,
            commands::feedback_prepare,
            commands::diagnostic_export,
            commands::reinstall_loader,
            commands::update_loader,
            commands::update_game_version,
            commands::remove_loader,
            commands::delete_version,
            commands::instance_info,
            commands::instance_metas,
            commands::instance_save_meta,
            commands::instance_rename,
            commands::instance_clone,
            commands::instance_set_icon,
            commands::instance_set_icon_image,
            commands::instance_icon_image,
            commands::instance_files,
            commands::instance_toggle_file,
            commands::instance_delete_file,
            commands::instance_thumb,
            commands::instance_mod_meta,
            commands::instance_open_content,
            commands::instance_config_tree,
            commands::instance_read_text,
            commands::instance_write_text,
            commands::instance_config_backups,
            commands::instance_restore_config_backup,
            commands::instance_delete_config_backup,
            commands::instance_import_files,
            commands::schematics_list,
            commands::schematics_mkdir,
            commands::schematics_rename,
            commands::schematics_move,
            commands::schematics_delete,
            commands::schematics_import,
            commands::schematics_preview,
            commands::schematics_materials,
            commands::schematics_export_materials,
            commands::schematics_scene,
            commands::schematics_textures,
            commands::schematics_duplicates,
            commands::instance_projection_status,
            commands::instance_install_projection_mods,
            commands::drop_inspect,
            commands::instance_import_mods,
            commands::instance_paths,
            commands::instance_worlds,
            commands::instance_world_seed,
            commands::instance_backups,
            commands::instance_backups_dir,
            commands::instance_backup_world,
            commands::instance_restore_backup,
            commands::instance_import_world,
            commands::instance_delete_backup,
            commands::instance_world_settings,
            commands::instance_save_world_settings,
            commands::instance_game_rule_lang,
            commands::modpack_inspect,
            commands::modpack_download,
            commands::link_probe,
            commands::link_download,
            commands::modpack_temp_remove,
            commands::modpack_import,
            commands::modpack_export_preview,
            commands::modpack_export,
            commands::modpack_update_preview,
            commands::modpack_update_apply,
            commands::instance_context,
            commands::instance_components,
            commands::check_instance_files,
            commands::repair_instance,
            commands::repair_preview,
            commands::repair_restore,
            commands::repair_backups,
            commands::repair_restore_at,
            commands::shader_support,
            commands::install_shader_loader,
            gameopts::game_options_presets,
            gameopts::save_game_options_preset,
            gameopts::apply_game_options_preset,
            gameopts::delete_game_options_preset,
            probes::probe_download_sources,
            commands::retry_failed_downloads,
            commands::modpack_retry_file,
            commands::retry_content_deps,
            commands::play_stats,
            commands::crash_analyze,
            commands::crash_export,
            commands::crash_export_feedback,
            commands::crash_rule_status,
            commands::crash_rule_rollback,
            commands::crash_undo_added_mods,
            commands::crash_share,
            commands::mod_updates,
            commands::instance_mod_check,
            commands::instance_install_deps,
            commands::mod_update_install,
            commands::mod_update_rollback,
            commands::cf_search,
            commands::cf_game_versions,
            commands::cf_files,
            commands::modrinth_search,
            commands::modrinth_files,
            commands::bbsmc_search,
            commands::bbsmc_files,
            commands::bbsmc_categories,
            commands::xyebbs_search,
            commands::xyebbs_files,
            commands::xyebbs_file_link,
            commands::xyebbs_test_credential,
            commands::ftb_search,
            commands::ftb_files,
            commands::ftb_inspect,
            commands::ftb_import,
            commands::content_projects,
            commands::project_detail,
            commands::project_description,
            commands::image_proxy,
            commands::project_translations,
            commands::translate_content,
            commands::ai_fetch_models,
            commands::ai_test_provider,
            commands::mcmod_names,
            commands::cf_file_link,
            commands::cf_install_file,
            commands::cf_install_world,
            commands::default_skin,
            commands::default_skins,
            commands::get_accounts,
            commands::create_offline_account,
            commands::remove_account,
            commands::select_account,
            commands::get_account_skin,
            commands::save_account_skin,
            commands::export_skin_to_customskinloader,
            commands::clear_account_skin,
            commands::export_account_skin,
            commands::upload_account_skin,
            commands::skin_library_list,
            commands::cape_library_list,
            commands::cape_library_save,
            commands::cape_library_remove,
            commands::cape_import,
            commands::cape_export,
            commands::account_cape_upload,
            commands::skin_library_import,
            commands::skin_library_save,
            commands::skin_library_from_account,
            commands::skin_library_from_player,
            commands::skin_library_rename,
            commands::skin_library_remove,
            commands::skin_library_apply,
            commands::littleskin_status,
            commands::littleskin_set_app,
            commands::littleskin_authorize,
            commands::littleskin_logout,
            commands::littleskin_closet,
            commands::littleskin_players,
            commands::littleskin_apply,
            commands::account_capes,
            commands::account_cape_preview,
            commands::cape_image,
            commands::cape_set_active,
            commands::ms_login_begin,
            commands::authlib_meta,
            commands::authlib_login,
            commands::authlib_login_select,
            commands::authlib_switch_profile,
            commands::authlib_switch_profile_password,
            commands::detect_java,
            commands::add_java,
            commands::java_runtime_majors,
            commands::install_java,
            commands::delete_java,
            commands::preflight_check,
            commands::launch_version,
            commands::launch_server,
            commands::lan_rooms,
            commands::lan_probe,
            commands::hall_rooms,
            commands::room_mod_check,
            commands::server_versions,
            commands::server_status,
            commands::public_ip_lookup,
            commands::server_start,
            commands::server_pack_import,
            commands::server_pack_remove,
            commands::server_command,
            commands::server_stop,
            commands::server_diagnostic,
            commands::server_backup_now,
            commands::server_backups,
            commands::server_backup_delete,
            commands::server_restore_backup,
            commands::server_mod_check,
            commands::server_mod_sync,
            commands::server_plugins,
            commands::server_plugin_toggle,
            commands::server_plugin_remove,
            commands::server_plugin_import,
            commands::server_plugins_updates,
            commands::server_plugin_update,
            commands::server_pack_export,
            commands::terracotta_prepare,
            commands::terracotta_status,
            commands::terracotta_host,
            commands::terracotta_join,
            commands::terracotta_reset,
            commands::terracotta_shutdown,
            commands::sakurafrp_test_token,
            commands::sakurafrp_account,
            commands::sakurafrp_nodes,
            commands::sakurafrp_tunnels,
            commands::sakurafrp_start,
            commands::sakurafrp_status,
            commands::sakurafrp_stop,
            commands::sakurafrp_delete_tunnel,
            commands::sakurafrp_delete_tunnels,
            commands::sakurafrp_bind_tunnel,
            commands::sakurafrp_edit_tunnel,
            commands::remember_server,
            commands::forget_server,
            commands::server_ping,
            commands::torrent_download,
            commands::kill_game,
            commands::import_background,
            commands::background_data_url,
            commands::pick_background_random,
        ])
        .build({
            // 建窗前把启动参数塞进窗口配置，运行时才能真正生效
            let mut context = tauri::generate_context!();
            if let Some(window) = context.config_mut().app.windows.first_mut() {
                window.additional_browser_args = Some(browser_args.to_string());
            }
            context
        })
        .expect("构建启动器失败");

    app.run(|_app, event| {
        if let tauri::RunEvent::Exit = event {
            terracotta::shutdown_blocking();
            sakurafrp::shutdown_blocking();
        }
    });
}
