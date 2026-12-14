// Kosmokopy — GTK4 file copier/mover
// Copyright (C) 2026 Dan Bright <dan@danbright.uk>
// Licensed under the GNU General Public License v3.0
//
// This code was primarily authored using artificial intelligence
// (Claude Opus 4.6 model).

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use std::collections::HashSet;

use gtk4::{gdk, gio, glib};
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CheckButton, Entry,
    FileDialog, Label, ListBox, Orientation, PolicyType, ProgressBar, ScrolledWindow, SelectionMode,
    Separator, TextView, Window, WrapMode,
};
use sha2::{Sha256, Digest};
use walkdir::WalkDir;

const APP_ID: &str = "dev.kosmokopy.app";
const WEBSITE: &str = "https://github.com/ConsciousUniverse/kosmokopy";

// ── Source selection state ──────────────────────────────────────────────

#[derive(Clone, Debug)]
enum SourceSelection {
    None,
    Directory(PathBuf),
    Files(Vec<PathBuf>),
    Remote(String, String), // (host, remote_path)
}

// ── Transfer mode ──────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum TransferMode {
    FilesOnly,
    FoldersAndFiles,
}

#[derive(Clone, Copy, PartialEq)]
enum TransferMethod {
    Standard,
    Rsync,
}

#[derive(Clone, Copy, PartialEq)]
enum ConflictMode {
    Skip,
    Overwrite,
    Rename,
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 && args[1] == "--version" {
        println!("kosmokopy {}", env!("CARGO_PKG_VERSION"));
        return glib::ExitCode::SUCCESS;
    }
    if args.len() > 1 && args[1] == "--cli" {
        std::process::exit(run_cli(&args[2..]));
    }
    let app = Application::builder().application_id(APP_ID).build();
    app.connect_startup(add_about_action);
    app.connect_activate(build_ui);
    app.run()
}

// -- About window ---------------------------------------------------------

/// Add the "app.about" action. On macOS, GTK already puts an
/// "About Kosmokopy" item in the application menu that calls this action;
/// on other systems the window's main menu calls it (see `build_ui`).
fn add_about_action(app: &Application) {
    let about = gio::SimpleAction::new("about", None);
    let app_weak = app.downgrade();
    about.connect_activate(move |_, _| {
        if let Some(app) = app_weak.upgrade() {
            show_about(app.active_window().as_ref());
        }
    });
    app.add_action(&about);
}

fn show_about(parent: Option<&Window>) {
    let authors: Vec<&str> = env!("CARGO_PKG_AUTHORS").split(':').collect();
    let dialog = gtk4::AboutDialog::builder()
        .program_name("Kosmokopy")
        .version(env!("CARGO_PKG_VERSION"))
        .comments("Copies or moves files, locally or over SSH, and checks every copy.")
        .website(WEBSITE)
        .copyright("Copyright (C) 2026 Dan Bright")
        .license_type(gtk4::License::Gpl30Only)
        .authors(authors)
        .modal(true)
        .build();
    let icon = glib::Bytes::from_static(include_bytes!("../appimage/kosmokopy.png"));
    if let Ok(logo) = gdk::Texture::from_bytes(&icon) {
        dialog.set_logo(Some(&logo));
    }
    dialog.set_transient_for(parent);
    dialog.present();
}

// ── CLI (headless) mode ────────────────────────────────────────────────

/// Run a transfer from the command line, printing JSON results to stdout.
///
/// Usage:
///   kosmokopy --cli [OPTIONS]
///
/// Helper to emit CLI JSON result and return an exit code.
fn cli_output_json(status: &str, s: &RunSummary) -> i32 {
    let mut j = JsonLine::new();
    j.text("status", status)
        .number("copied", s.copied as u64)
        .list("skipped", &s.skipped)
        .number("excluded_files", s.excluded_files as u64)
        .number("excluded_dirs", s.excluded_dirs as u64)
        .list("errors", &s.errors)
        .text_or_null("log", s.log.as_deref());
    println!("{}", j.finish());
    if !s.errors.is_empty() { 2 } else { 0 }
}

/// Required:
///   --src <path|host:/path>      Source directory or remote
///   --dst <path|host:/path>      Destination directory or remote
///
/// Optional:
///   --move                       Move instead of copy
///   --conflict <skip|overwrite|rename>   Conflict mode (default: skip)
///   --strip-spaces               Remove spaces from filenames
///   --resume                     Keep partly copied files so a later run can
///                                finish them (needs --method rsync)
///   --mode <files|folders>       Transfer mode (default: folders)
///   --method <standard|rsync>    Transfer method (default: standard)
///   --exclude <pattern>          Exclusion pattern (repeatable)
///   --src-files <file1,file2>    Comma-separated list of individual source files
fn run_cli(args: &[String]) -> i32 {
    let mut src: Option<String> = None;
    let mut dst: Option<String> = None;
    let mut do_move = false;
    let mut conflict_mode = ConflictMode::Skip;
    let mut strip_spaces = false;
    let mut resume = false;
    let mut transfer_mode = TransferMode::FoldersAndFiles;
    let mut transfer_method = TransferMethod::Standard;
    let mut patterns: Vec<String> = Vec::new();
    let mut src_files: Option<Vec<PathBuf>> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--src" => {
                i += 1;
                src = args.get(i).cloned();
            }
            "--dst" => {
                i += 1;
                dst = args.get(i).cloned();
            }
            "--move" => do_move = true,
            "--conflict" => {
                i += 1;
                if let Some(val) = args.get(i) {
                    conflict_mode = match val.as_str() {
                        "overwrite" => ConflictMode::Overwrite,
                        "rename" => ConflictMode::Rename,
                        _ => ConflictMode::Skip,
                    };
                }
            }
            "--strip-spaces" => strip_spaces = true,
            "--resume" => resume = true,
            "--mode" => {
                i += 1;
                if let Some(val) = args.get(i) {
                    transfer_mode = match val.as_str() {
                        "files" => TransferMode::FilesOnly,
                        _ => TransferMode::FoldersAndFiles,
                    };
                }
            }
            "--method" => {
                i += 1;
                if let Some(val) = args.get(i) {
                    transfer_method = match val.as_str() {
                        "rsync" => TransferMethod::Rsync,
                        _ => TransferMethod::Standard,
                    };
                }
            }
            "--exclude" => {
                i += 1;
                if let Some(val) = args.get(i) {
                    patterns.push(val.clone());
                }
            }
            "--src-files" => {
                i += 1;
                if let Some(val) = args.get(i) {
                    src_files = Some(
                        val.split(',')
                            .map(|s| PathBuf::from(s.trim()))
                            .collect(),
                    );
                }
            }
            other => {
                eprintln!("Unknown option: {}", other);
                return 1;
            }
        }
        i += 1;
    }

    let dst = match dst {
        Some(d) => d,
        None => {
            eprintln!("--dst is required");
            return 1;
        }
    };

    // Build source selection
    let source_sel = if let Some(files) = src_files {
        SourceSelection::Files(files)
    } else if let Some(s) = src {
        let (host, path) = parse_destination(&s);
        match host {
            Some(h) => SourceSelection::Remote(h, path),
            None => SourceSelection::Directory(PathBuf::from(path)),
        }
    } else {
        eprintln!("--src or --src-files is required");
        return 1;
    };

    if resume && transfer_method != TransferMethod::Rsync {
        eprintln!("--resume works only with --method rsync");
        return 1;
    }

    let (tx, rx) = mpsc::channel::<WorkerMsg>();
    let cancel_flag = Arc::new(AtomicBool::new(false));

    // Handle Ctrl+C gracefully in CLI mode
    {
        let cancel_flag_c = cancel_flag.clone();
        let _ = ctrlc::set_handler(move || {
            cancel_flag_c.store(true, Ordering::SeqCst);
            eprintln!("\nCancelling…");
        });
    }

    let job = TransferJob {
        source: source_sel,
        destination: dst,
        settings: Settings {
            do_move,
            conflict_mode,
            strip_spaces,
            transfer_mode,
            method: transfer_method,
            resume,
        },
        patterns,
    };
    // The transfer runs on its own thread so that this one can answer its
    // messages (the resume question gets no answer here, which stops the run).
    let worker = thread::spawn(move || run_transfer(job, "command line", cancel_flag, tx));

    // Collect results from the transfer
    let mut code = None;
    for msg in rx {
        match msg {
            WorkerMsg::Finished(summary) => {
                code = Some(cli_output_json("finished", &summary));
                break;
            }
            WorkerMsg::Cancelled(summary) => {
                code = Some(cli_output_json("cancelled", &summary));
                break;
            }
            WorkerMsg::Error { message, log } => {
                let mut j = JsonLine::new();
                j.text("status", "error")
                    .text("message", &message)
                    .text_or_null("log", log.as_deref());
                println!("{}", j.finish());
                code = Some(1);
                break;
            }
            WorkerMsg::Progress { .. } => {
                // Silently consume progress messages in CLI mode
            }
            WorkerMsg::ResumeUnavailable { .. } => {
                // There is no one to ask on the command line. Dropping the
                // reply tells the transfer to stop with an error.
            }
        }
    }

    // The transfer sends its result before it has finished tidying up (removing
    // its temporary folder, for example), so wait for it before exiting.
    let _ = worker.join();
    code.unwrap_or_else(|| {
        eprintln!("Worker channel closed without result");
        1
    })
}

// -- Running a transfer --------------------------------------------------------

/// How a run treats files: copy or move, what to do when a file is already at
/// the destination, whether to strip spaces, folder structure, and method.
#[derive(Clone, Copy)]
struct Settings {
    do_move: bool,
    conflict_mode: ConflictMode,
    strip_spaces: bool,
    transfer_mode: TransferMode,
    method: TransferMethod,
    /// rsync only: keep partly copied files so a later run can finish them.
    resume: bool,
}

/// Everything one run needs, as chosen in the window or on the command line.
struct TransferJob {
    source: SourceSelection,
    /// The destination as typed: a local path or host:/path.
    destination: String,
    settings: Settings,
    patterns: Vec<String>,
}

/// What a run reports when it ends: the counts and messages for the window or
/// the command line, and where its log was written.
struct RunSummary {
    copied: usize,
    skipped: Vec<String>,
    excluded_files: usize,
    excluded_dirs: usize,
    errors: Vec<String>,
    log: Option<String>,
}

/// Messages from the transfer thread to the window or the command line.
enum WorkerMsg {
    Progress {
        done: usize,
        total: usize,
        file: String,
    },
    Finished(RunSummary),
    Cancelled(RunSummary),
    Error {
        message: String,
        log: Option<String>,
    },
    /// rsync cannot resume interrupted transfers between the machines in this
    /// run. The transfer waits for a reply: true to go on without resuming,
    /// false to stop. If the reply is dropped unanswered (on the command
    /// line), the run stops with an error.
    ResumeUnavailable {
        reason: String,
        reply: mpsc::Sender<bool>,
    },
}

/// Open the run's log, then hand the work to the routine for this kind of
/// source and destination (each on this machine or a remote host).
fn run_transfer(job: TransferJob, interface: &str, cancel_flag: Arc<AtomicBool>, tx: mpsc::Sender<WorkerMsg>) {
    let log_dir = transfer_log_dir();
    let mut rec = match TransferLog::start(&log_dir, &job, interface, tx.clone()) {
        Ok(rec) => rec,
        Err(e) => {
            let _ = tx.send(WorkerMsg::Error {
                message: format!(
                    "Could not write the transfer log in {}: {}. Nothing was transferred.",
                    log_dir.display(),
                    e
                ),
                log: None,
            });
            return;
        }
    };

    let mut s = job.settings;
    if s.method == TransferMethod::Rsync && s.resume {
        match settle_resume(&job, &tx, &mut rec) {
            Some(resume) => s.resume = resume,
            None => return,
        }
    }
    let (dst_host, dst_path) = parse_destination(&job.destination);
    match (&job.source, dst_host) {
        (SourceSelection::Remote(src_host, src_path), Some(dst_host)) => run_remote_to_remote_worker(
            src_host, src_path, &dst_host, &dst_path, s, &job.patterns, &cancel_flag, &mut rec,
        ),
        (SourceSelection::Remote(src_host, src_path), None) => run_remote_to_local_worker(
            src_host, src_path, &dst_path, s, &job.patterns, &cancel_flag, &mut rec,
        ),
        (source, Some(dst_host)) => run_local_to_remote_worker(
            source, &dst_host, &dst_path, s, &job.patterns, &cancel_flag, &mut rec,
        ),
        (source, None) => run_local_to_local_worker(
            source, &dst_path, s, &job.patterns, &cancel_flag, &mut rec,
        ),
    }
    rec.end_if_still_open();
}

/// With "Resume interrupted transfers" chosen, test before the first file that
/// rsync can keep and reuse partly copied files on every machine in the run.
/// If it cannot, ask (in the window) whether to go on without resuming.
/// Returns whether to resume, or None when the run has ended.
fn settle_resume(job: &TransferJob, tx: &mpsc::Sender<WorkerMsg>, rec: &mut TransferLog) -> Option<bool> {
    if let Err(e) = rsync_check() {
        rec.fail_run(e);
        return None;
    }
    let mut hosts: Vec<String> = Vec::new();
    if let SourceSelection::Remote(host, _) = &job.source {
        hosts.push(host.clone());
    }
    if let (Some(host), _) = parse_destination(&job.destination) {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    for host in &hosts {
        if let Err(e) = ssh_check(host) {
            rec.fail_run(e);
            return None;
        }
    }
    let reason = match resume_problem(&hosts) {
        None => return Some(true),
        Some(reason) => reason,
    };

    let (reply_tx, reply_rx) = mpsc::channel();
    let _ = tx.send(WorkerMsg::ResumeUnavailable { reason: reason.clone(), reply: reply_tx });
    let answer = reply_rx.recv();
    rec.resume_unavailable(&reason, answer == Ok(true));
    match answer {
        Ok(true) => Some(false),
        Ok(false) => {
            rec.cancel_because(Some(&format!(
                "Stopped before transferring anything, as interrupted transfers cannot be resumed: {}",
                reason
            )));
            None
        }
        Err(_) => {
            rec.fail_run(format!(
                "Interrupted transfers cannot be resumed: {}. Nothing was transferred; run again without --resume to copy without resuming.",
                reason
            ));
            None
        }
    }
}

// ── UI construction ────────────────────────────────────────────────────

fn build_ui(app: &Application) {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Kosmokopy")
        .default_width(560)
        .default_height(520)
        .resizable(true)
        .build();

    // macOS shows "About Kosmokopy" in its own application menu. Elsewhere
    // the usual place is a main menu button in the window's title bar.
    if !cfg!(target_os = "macos") {
        let menu = gio::Menu::new();
        menu.append(Some("About Kosmokopy"), Some("app.about"));
        let menu_button = gtk4::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&menu)
            .primary(true)
            .tooltip_text("Main menu")
            .build();
        let header = gtk4::HeaderBar::new();
        header.pack_end(&menu_button);
        window.set_titlebar(Some(&header));
    }

    let root = GtkBox::new(Orientation::Vertical, 12);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);

    // ── Source selection ───────────────────────────────────────────────
    let src_heading = Label::new(Some("Source:"));
    src_heading.set_halign(Align::Start);
    root.append(&src_heading);

    let src_row = GtkBox::new(Orientation::Horizontal, 8);
    let src_entry = Entry::new();
    src_entry.set_hexpand(true);
    src_entry.set_placeholder_text(Some("Local path or host:/remote/path"));

    let btn_browse_folder = Button::with_label("Browse Folder…");
    let btn_browse_files = Button::with_label("Browse Files…");
    let btn_browse_remote_src = Button::with_label("Browse Remote…");

    src_row.append(&src_entry);
    src_row.append(&btn_browse_folder);
    src_row.append(&btn_browse_files);
    src_row.append(&btn_browse_remote_src);
    root.append(&src_row);



    // ── Destination directory ─────────────────────────────────────────
    let dst_row = dir_row_editable("Destination Directory:");
    let dst_entry: Entry = dst_row.2.clone();
    let btn_browse_remote_dst = Button::with_label("Browse Remote…");
    dst_row.0.append(&btn_browse_remote_dst);
    root.append(&dst_row.0);

    // ── Copy / Move toggle ────────────────────────────────────────────
    let mode_box = GtkBox::new(Orientation::Horizontal, 12);
    let chk_copy = CheckButton::with_label("Copy");
    let chk_move = CheckButton::with_label("Move");
    chk_move.set_group(Some(&chk_copy));
    chk_copy.set_active(true);
    mode_box.append(&chk_copy);
    mode_box.append(&chk_move);
    root.append(&mode_box);

    // ── Transfer mode: Files only / Folders and files ─────────────────
    let transfer_box = GtkBox::new(Orientation::Horizontal, 12);
    let chk_files_only = CheckButton::with_label("Files only");
    let chk_folders_files = CheckButton::with_label("Folders and files");
    chk_folders_files.set_group(Some(&chk_files_only));
    chk_files_only.set_active(true);
    transfer_box.append(&chk_files_only);
    transfer_box.append(&chk_folders_files);
    root.append(&transfer_box);

    // ── Transfer method ──────────────────────────────────────────────
    let method_box = GtkBox::new(Orientation::Horizontal, 12);
    let method_label = Label::new(Some("Transfer method:"));
    method_label.set_halign(Align::Start);
    let chk_standard = CheckButton::with_label("Standard (cp/scp)");
    let chk_rsync = CheckButton::with_label("rsync");
    chk_rsync.set_group(Some(&chk_standard));
    chk_standard.set_active(true);
    method_box.append(&method_label);
    method_box.append(&chk_standard);
    method_box.append(&chk_rsync);

    // Only rsync can resume, so the box is usable only with rsync chosen. It is
    // also turned off when a run finds that rsync cannot resume between the
    // chosen machines, until the source or destination is changed.
    const RESUME_TIP: &str = "Keep partly copied files so that the next run can finish them (rsync only)";
    let chk_resume = CheckButton::with_label("Resume interrupted transfers");
    chk_resume.set_sensitive(false);
    chk_resume.set_tooltip_text(Some(RESUME_TIP));
    method_box.append(&chk_resume);
    root.append(&method_box);
    let resume_blocked = Rc::new(Cell::new(false));
    chk_rsync.connect_toggled({
        let chk_resume = chk_resume.clone();
        let resume_blocked = resume_blocked.clone();
        move |rsync| chk_resume.set_sensitive(rsync.is_active() && !resume_blocked.get())
    });

    root.append(&Separator::new(Orientation::Horizontal));

    // ── Exclusions ────────────────────────────────────────────────────
    let excl_heading = Label::new(Some("Exclusions:"));
    excl_heading.set_halign(Align::Start);
    root.append(&excl_heading);

    let excl_btn_row = GtkBox::new(Orientation::Horizontal, 8);
    let btn_excl_dirs = Button::with_label("Exclude Directories…");
    let btn_excl_files = Button::with_label("Exclude Files…");
    let btn_excl_clear = Button::with_label("Clear");
    excl_btn_row.append(&btn_excl_dirs);
    excl_btn_row.append(&btn_excl_files);
    excl_btn_row.append(&btn_excl_clear);
    root.append(&excl_btn_row);

    // Manual pattern entry row
    let pattern_row = GtkBox::new(Orientation::Horizontal, 8);
    let pattern_entry = Entry::new();
    pattern_entry.set_hexpand(true);
    pattern_entry.set_placeholder_text(Some("Pattern (e.g. *.jpg, /tmp*, test_*)"));
    let btn_add_file_pattern = Button::with_label("+ File Pattern");
    let btn_add_dir_pattern = Button::with_label("+ Dir Pattern");
    pattern_row.append(&pattern_entry);
    pattern_row.append(&btn_add_file_pattern);
    pattern_row.append(&btn_add_dir_pattern);
    root.append(&pattern_row);

    let excl_view = TextView::new();
    excl_view.set_editable(false);
    excl_view.set_cursor_visible(false);
    excl_view.set_wrap_mode(WrapMode::WordChar);
    excl_view.set_monospace(true);

    let excl_scroll = ScrolledWindow::builder()
        .child(&excl_view)
        .min_content_height(80)
        .vexpand(true)
        .build();
    root.append(&excl_scroll);

    // Shared exclusion state: dirs stored as "/dirname", files as "filename",
    // wildcard dir patterns as "~/pattern", wildcard file patterns as "~pattern"
    let exclusions: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    // ── Conflict handling ──────────────────────────────────────────
    let conflict_label = Label::new(Some("If file already exists:"));
    conflict_label.set_halign(Align::Start);
    root.append(&conflict_label);

    let conflict_row = GtkBox::new(Orientation::Horizontal, 12);
    let chk_skip = CheckButton::with_label("Skip");
    chk_skip.set_active(true);
    let chk_overwrite = CheckButton::with_label("Overwrite");
    chk_overwrite.set_group(Some(&chk_skip));
    let chk_rename = CheckButton::with_label("Auto-rename");
    chk_rename.set_group(Some(&chk_skip));
    conflict_row.append(&chk_skip);
    conflict_row.append(&chk_overwrite);
    conflict_row.append(&chk_rename);
    root.append(&conflict_row);

    let chk_strip_spaces = CheckButton::with_label("Remove spaces from filenames");
    chk_strip_spaces.set_active(false);
    root.append(&chk_strip_spaces);

    // A new source or destination may involve other machines, so the resume
    // box can be tried again.
    for entry in [&src_entry, &dst_entry] {
        entry.connect_changed({
            let chk_resume = chk_resume.clone();
            let chk_rsync = chk_rsync.clone();
            let resume_blocked = resume_blocked.clone();
            move |_| {
                if resume_blocked.replace(false) {
                    chk_resume.set_sensitive(chk_rsync.is_active());
                    chk_resume.set_tooltip_text(Some(RESUME_TIP));
                }
            }
        });
    }

    root.append(&Separator::new(Orientation::Horizontal));

    // ── Progress area ─────────────────────────────────────────────────
    let progress_bar = ProgressBar::new();
    progress_bar.set_show_text(true);
    progress_bar.set_text(Some("Ready"));
    root.append(&progress_bar);

    let status_label = Label::new(Some(""));
    status_label.set_halign(Align::Start);
    status_label.set_wrap(true);
    root.append(&status_label);

    // ── Start button ──────────────────────────────────────────────────
    let btn_start = Button::with_label("Transfer");
    btn_start.add_css_class("suggested-action");
    root.append(&btn_start);

    // ── Cancel button (hidden until a transfer is running) ────────────
    let btn_cancel = Button::with_label("Cancel");
    btn_cancel.add_css_class("destructive-action");
    btn_cancel.set_visible(false);
    root.append(&btn_cancel);

    window.set_child(Some(&root));

    // ── Shared source-selection state ─────────────────────────────────
    let source_selection = Rc::new(RefCell::new(SourceSelection::None));

    // ── Browse Folder button ──────────────────────────────────────────
    {
        let win_clone = window.clone();
        let src_entry_c = src_entry.clone();
        let source_sel = source_selection.clone();
        btn_browse_folder.connect_clicked(move |_| {
            let dialog = FileDialog::builder()
                .title("Select source folder")
                .modal(true)
                .build();
            let src_entry_c2 = src_entry_c.clone();
            let source_sel2 = source_sel.clone();
            dialog.select_folder(
                Some(&win_clone),
                gtk4::gio::Cancellable::NONE,
                move |result| {
                    if let Ok(file) = result {
                        if let Some(path) = file.path() {
                            src_entry_c2.set_text(&path.to_string_lossy());
                            *source_sel2.borrow_mut() = SourceSelection::Directory(path);
                        }
                    }
                },
            );
        });
    }

    // ── Browse Files button ───────────────────────────────────────────
    {
        let win_clone = window.clone();
        let src_entry_c = src_entry.clone();
        let source_sel = source_selection.clone();
        btn_browse_files.connect_clicked(move |_| {
            let dialog = FileDialog::builder()
                .title("Select files")
                .modal(true)
                .build();
            let src_entry_c2 = src_entry_c.clone();
            let source_sel2 = source_sel.clone();
            dialog.open_multiple(
                Some(&win_clone),
                gtk4::gio::Cancellable::NONE,
                move |result| {
                    if let Ok(files) = result {
                        let mut paths = Vec::new();
                        for i in 0..files.n_items() {
                            if let Some(obj) = files.item(i) {
                                if let Ok(gfile) = obj.downcast::<gtk4::gio::File>() {
                                    if let Some(p) = gfile.path() {
                                        paths.push(p);
                                    }
                                }
                            }
                        }
                        if !paths.is_empty() {
                            let display = if paths.len() == 1 {
                                paths[0].to_string_lossy().to_string()
                            } else {
                                format!("{} files selected", paths.len())
                            };
                            src_entry_c2.set_text(&display);
                            *source_sel2.borrow_mut() = SourceSelection::Files(paths);
                        }
                    }
                },
            );
        });
    }

    // ── Destination browse ────────────────────────────────────────────
    {
        let win_clone = window.clone();
        let dst_entry_c = dst_entry.clone();
        dst_row.1.connect_clicked(move |_| {
            pick_folder(&win_clone, dst_entry_c.clone());
        });
    }

    // ── Browse Remote — Source ─────────────────────────────────────────
    {
        let win_clone = window.clone();
        let src_entry_c = src_entry.clone();
        let source_sel = source_selection.clone();
        btn_browse_remote_src.connect_clicked(move |_| {
            let current = src_entry_c.text().to_string();
            let src_entry_c2 = src_entry_c.clone();
            let source_sel2 = source_sel.clone();
            show_remote_browser(&win_clone, &current, false, move |selected| {
                src_entry_c2.set_text(&selected);
                // Parse as Remote source
                if let Some(pos) = selected.find(':') {
                    let host = selected[..pos].to_string();
                    let path = selected[pos + 1..].to_string();
                    *source_sel2.borrow_mut() = SourceSelection::Remote(host, path);
                }
            });
        });
    }

    // ── Browse Remote — Destination ───────────────────────────────────
    {
        let win_clone = window.clone();
        let dst_entry_c = dst_entry.clone();
        btn_browse_remote_dst.connect_clicked(move |_| {
            let current = dst_entry_c.text().to_string();
            let dst_entry_c2 = dst_entry_c.clone();
            show_remote_browser(&win_clone, &current, true, move |selected| {
                dst_entry_c2.set_text(&selected);
            });
        });
    }

    // ── Exclusion buttons ─────────────────────────────────────────────
    {
        let win = window.clone();
        let source_sel = source_selection.clone();
        let excls = exclusions.clone();
        let view = excl_view.clone();
        btn_excl_dirs.connect_clicked(move |_| {
            let src = source_sel.borrow().clone();
            let initial = match &src {
                SourceSelection::Directory(p) => Some(p.clone()),
                _ => None,
            };
            let dialog = FileDialog::builder()
                .title("Select directory to exclude")
                .modal(true)
                .build();
            if let Some(ref dir) = initial {
                dialog.set_initial_folder(Some(&gtk4::gio::File::for_path(dir)));
            }
            let excls2 = excls.clone();
            let view2 = view.clone();
            dialog.select_folder(Some(&win), gtk4::gio::Cancellable::NONE, move |result| {
                if let Ok(file) = result {
                    if let Some(path) = file.path() {
                        let dir_name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let entry = format!("/{}", dir_name);
                        let mut list = excls2.borrow_mut();
                        if !list.contains(&entry) {
                            list.push(entry);
                        }
                        refresh_exclusion_view(&view2, &list);
                    }
                }
            });
        });
    }

    {
        let win = window.clone();
        let source_sel = source_selection.clone();
        let excls = exclusions.clone();
        let view = excl_view.clone();
        btn_excl_files.connect_clicked(move |_| {
            let src = source_sel.borrow().clone();
            let initial = match &src {
                SourceSelection::Directory(p) => Some(p.clone()),
                _ => None,
            };
            let dialog = FileDialog::builder()
                .title("Select files to exclude")
                .modal(true)
                .build();
            if let Some(ref dir) = initial {
                dialog.set_initial_folder(Some(&gtk4::gio::File::for_path(dir)));
            }
            let excls2 = excls.clone();
            let view2 = view.clone();
            dialog.open_multiple(Some(&win), gtk4::gio::Cancellable::NONE, move |result| {
                if let Ok(files) = result {
                    let mut list = excls2.borrow_mut();
                    for i in 0..files.n_items() {
                        if let Some(obj) = files.item(i) {
                            if let Ok(gfile) = obj.downcast::<gtk4::gio::File>() {
                                if let Some(p) = gfile.path() {
                                    let fname = p
                                        .file_name()
                                        .map(|n| n.to_string_lossy().to_string())
                                        .unwrap_or_default();
                                    if !list.contains(&fname) {
                                        list.push(fname);
                                    }
                                }
                            }
                        }
                    }
                    refresh_exclusion_view(&view2, &list);
                }
            });
        });
    }

    {
        let excls = exclusions.clone();
        let view = excl_view.clone();
        btn_excl_clear.connect_clicked(move |_| {
            excls.borrow_mut().clear();
            view.buffer().set_text("");
        });
    }

    // ── Manual pattern buttons ────────────────────────────────────────
    {
        let excls = exclusions.clone();
        let view = excl_view.clone();
        let entry = pattern_entry.clone();
        btn_add_file_pattern.connect_clicked(move |_| {
            let text = entry.text().to_string().trim().to_string();
            if text.is_empty() {
                return;
            }
            // File wildcard pattern stored as "~pattern"
            let pattern = format!("~{}", text);
            let mut list = excls.borrow_mut();
            if !list.contains(&pattern) {
                list.push(pattern);
            }
            refresh_exclusion_view(&view, &list);
            entry.set_text("");
        });
    }

    {
        let excls = exclusions.clone();
        let view = excl_view.clone();
        let entry = pattern_entry.clone();
        btn_add_dir_pattern.connect_clicked(move |_| {
            let text = entry.text().to_string().trim().to_string();
            if text.is_empty() {
                return;
            }
            // Dir wildcard pattern stored as "~/pattern"
            let pattern = format!("~/{}", text);
            let mut list = excls.borrow_mut();
            if !list.contains(&pattern) {
                list.push(pattern);
            }
            refresh_exclusion_view(&view, &list);
            entry.set_text("");
        });
    }

    // ── Start button logic ────────────────────────────────────────────
    let running = Rc::new(RefCell::new(false));

    btn_start.connect_clicked({
        let source_selection = source_selection.clone();
        let src_entry = src_entry.clone();
        let dst_entry = dst_entry.clone();
        let chk_move = chk_move.clone();
        let chk_folders_files = chk_folders_files.clone();
        let chk_overwrite = chk_overwrite.clone();
        let chk_rename = chk_rename.clone();
        let chk_strip_spaces = chk_strip_spaces.clone();
        let chk_rsync = chk_rsync.clone();
        let chk_resume = chk_resume.clone();
        let resume_blocked = resume_blocked.clone();
        let exclusions = exclusions.clone();
        let progress_bar = progress_bar.clone();
        let status_label = status_label.clone();
        let btn_start = btn_start.clone();
        let btn_cancel = btn_cancel.clone();
        let running = running.clone();
        let window = window.clone();

        move |_| {
            if *running.borrow() {
                return;
            }

            let src_text = src_entry.text().to_string().trim().to_string();
            let dst = dst_entry.text().to_string();

            // Determine source: if the entry contains text, parse it;
            // otherwise fall back to the source_selection set by browse buttons.
            let source_sel = if !src_text.is_empty() {
                let (host, path) = parse_destination(&src_text);
                match host {
                    Some(h) => SourceSelection::Remote(h, path),
                    None => {
                        // Local path — could be a file or directory
                        let p = PathBuf::from(&path);
                        if p.is_file() {
                            SourceSelection::Files(vec![p])
                        } else {
                            SourceSelection::Directory(p)
                        }
                    }
                }
            } else {
                source_selection.borrow().clone()
            };

            match &source_sel {
                SourceSelection::None => {
                    status_label.set_text("Please select a source (folder, files, or remote).");
                    return;
                }
                SourceSelection::Directory(p) if p.to_string_lossy() == dst => {
                    status_label.set_text("Source and destination must be different.");
                    return;
                }
                _ => {}
            }

            if dst.is_empty() {
                status_label.set_text("Please select or type a destination directory.");
                return;
            }

            let do_move = chk_move.is_active();
            let conflict_mode = if chk_overwrite.is_active() {
                ConflictMode::Overwrite
            } else if chk_rename.is_active() {
                ConflictMode::Rename
            } else {
                ConflictMode::Skip
            };
            let strip_spaces = chk_strip_spaces.is_active();
            let transfer_mode = if chk_folders_files.is_active() {
                TransferMode::FoldersAndFiles
            } else {
                TransferMode::FilesOnly
            };
            let transfer_method = if chk_rsync.is_active() {
                TransferMethod::Rsync
            } else {
                TransferMethod::Standard
            };
            let resume = transfer_method == TransferMethod::Rsync
                && chk_resume.is_active()
                && chk_resume.is_sensitive();

            let patterns: Vec<String> = exclusions.borrow().clone();

            *running.borrow_mut() = true;
            btn_start.set_sensitive(false);
            btn_cancel.set_visible(true);
            progress_bar.set_fraction(0.0);
            progress_bar.set_text(Some("Scanning…"));
            status_label.set_text("");

            // Cancel flag shared between UI and worker thread
            let cancel_flag = Arc::new(AtomicBool::new(false));

            // Wire Cancel button
            {
                let cancel_flag_c = cancel_flag.clone();
                let btn_cancel_c = btn_cancel.clone();
                btn_cancel_c.connect_clicked(move |btn| {
                    cancel_flag_c.store(true, Ordering::SeqCst);
                    btn.set_sensitive(false);
                    btn.set_label("Cancelling…");
                });
            }

            // Channel for worker → UI communication
            let (tx, rx) = mpsc::channel::<WorkerMsg>();

            // Run the transfer on its own thread
            let job = TransferJob {
                source: source_sel,
                destination: dst.clone(),
                settings: Settings {
                    do_move,
                    conflict_mode,
                    strip_spaces,
                    transfer_mode,
                    method: transfer_method,
                    resume,
                },
                patterns,
            };
            let cancel_flag_w = cancel_flag.clone();
            thread::spawn(move || run_transfer(job, "window", cancel_flag_w, tx));

            // Poll for messages on the glib main loop
            let progress_bar_c = progress_bar.clone();
            let status_label_c = status_label.clone();
            let btn_start_c = btn_start.clone();
            let btn_cancel_c = btn_cancel.clone();
            let window_c = window.clone();
            let running_c = running.clone();
            let chk_resume_c = chk_resume.clone();
            let resume_blocked_c = resume_blocked.clone();
            // Set when the person chose to stop at the resume question, so the
            // run's end needs no further dialog.
            let stopped_at_question = Rc::new(Cell::new(false));

            glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
                while let Ok(msg) = rx.try_recv() {
                    match msg {
                        WorkerMsg::ResumeUnavailable { reason, reply } => {
                            resume_blocked_c.set(true);
                            chk_resume_c.set_active(false);
                            chk_resume_c.set_sensitive(false);
                            chk_resume_c.set_tooltip_text(Some(&format!(
                                "Not available between these machines: {}. Change the source or destination to try again.",
                                reason
                            )));
                            progress_bar_c.set_text(Some("Waiting for your answer"));
                            let question = gtk4::AlertDialog::builder()
                                .modal(true)
                                .message("Interrupted transfers cannot be resumed")
                                .detail(format!(
                                    "Kosmokopy tested this before starting: {}.\n\nIf you continue, the transfer runs without resuming: a file that is only partly copied when a transfer is interrupted will be copied again from the start next time.",
                                    reason
                                ))
                                .buttons(["Stop", "Continue without resuming"])
                                .cancel_button(0)
                                .default_button(1)
                                .build();
                            let stopped = stopped_at_question.clone();
                            let progress = progress_bar_c.clone();
                            question.choose(Some(&window_c), gio::Cancellable::NONE, move |answer| {
                                let go_on = matches!(answer, Ok(1));
                                if go_on {
                                    progress.set_text(Some("Scanning..."));
                                } else {
                                    stopped.set(true);
                                }
                                let _ = reply.send(go_on);
                            });
                        }
                        WorkerMsg::Progress { done, total, file } => {
                            let frac = if total > 0 {
                                done as f64 / total as f64
                            } else {
                                0.0
                            };
                            progress_bar_c.set_fraction(frac);
                            let filename = Path::new(&file)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or(file);
                            progress_bar_c
                                .set_text(Some(&format!("{}/{} — {}", done, total, filename)));
                        }
                        WorkerMsg::Finished(RunSummary {
                            copied,
                            skipped,
                            excluded_files,
                            excluded_dirs,
                            errors,
                            log,
                        }) => {
                            progress_bar_c.set_fraction(1.0);
                            let verb = if do_move { "Moved" } else { "Copied" };
                            let mut excl_parts = Vec::new();
                            if excluded_files > 0 {
                                excl_parts.push(format!("{} file(s)", excluded_files));
                            }
                            if excluded_dirs > 0 {
                                excl_parts.push(format!("{} dir(s)", excluded_dirs));
                            }
                            let excl_str = if excl_parts.is_empty() {
                                "0".to_string()
                            } else {
                                excl_parts.join(", ")
                            };
                            let summary = format!(
                                "{} {} file(s), {} skipped, {} excluded.",
                                verb, copied, skipped.len(), excl_str
                            );
                            progress_bar_c.set_text(Some("Complete"));
                            status_label_c.set_text(&summary);
                            btn_start_c.set_sensitive(true);
                            btn_cancel_c.set_visible(false);
                            btn_cancel_c.set_sensitive(true);
                            btn_cancel_c.set_label("Cancel");
                            *running_c.borrow_mut() = false;

                            let title = if errors.is_empty() && skipped.is_empty() {
                                "Complete"
                            } else if !errors.is_empty() {
                                "Completed with errors"
                            } else {
                                "Completed with skipped files"
                            };

                            let note = kept_sources_note(do_move, &skipped);

                            // Combine skipped and errors for the dialog
                            let mut all_notes = Vec::new();
                            if !skipped.is_empty() {
                                all_notes.push(format!("Skipped ({}):", skipped.len()));
                                all_notes.extend(skipped);
                            }
                            if !errors.is_empty() {
                                all_notes.push(format!("Errors ({}):", errors.len()));
                                all_notes.extend(errors);
                            }
                            show_result_dialog(&window_c, title, &with_log_path(&summary, &log), note.as_deref(), &all_notes);

                            return glib::ControlFlow::Break;
                        }
                        WorkerMsg::Error { message: e, log } => {
                            progress_bar_c.set_fraction(0.0);
                            progress_bar_c.set_text(Some("Error"));
                            status_label_c.set_text(&e);
                            btn_start_c.set_sensitive(true);
                            btn_cancel_c.set_visible(false);
                            btn_cancel_c.set_sensitive(true);
                            btn_cancel_c.set_label("Cancel");
                            *running_c.borrow_mut() = false;

                            show_result_dialog(&window_c, "Error", &with_log_path(&e, &log), None, &[]);

                            return glib::ControlFlow::Break;
                        }
                        WorkerMsg::Cancelled(RunSummary {
                            copied,
                            skipped,
                            excluded_files,
                            excluded_dirs,
                            errors,
                            log,
                        }) => {
                            let verb = if do_move { "Moved" } else { "Copied" };
                            let mut excl_parts = Vec::new();
                            if excluded_files > 0 {
                                excl_parts.push(format!("{} file(s)", excluded_files));
                            }
                            if excluded_dirs > 0 {
                                excl_parts.push(format!("{} dir(s)", excluded_dirs));
                            }
                            let excl_str = if excl_parts.is_empty() {
                                "0".to_string()
                            } else {
                                excl_parts.join(", ")
                            };
                            let summary = format!(
                                "Cancelled. {} {} file(s) before stopping, {} skipped, {} excluded.",
                                verb, copied, skipped.len(), excl_str
                            );
                            progress_bar_c.set_text(Some("Cancelled"));
                            status_label_c.set_text(&summary);
                            btn_start_c.set_sensitive(true);
                            btn_cancel_c.set_visible(false);
                            btn_cancel_c.set_sensitive(true);
                            btn_cancel_c.set_label("Cancel");
                            *running_c.borrow_mut() = false;

                            if stopped_at_question.get() {
                                progress_bar_c.set_text(Some("Stopped"));
                                status_label_c.set_text("Stopped; nothing was transferred.");
                                return glib::ControlFlow::Break;
                            }

                            let note = kept_sources_note(do_move, &skipped);
                            let mut all_notes = Vec::new();
                            if !skipped.is_empty() {
                                all_notes.push(format!("Skipped ({}):", skipped.len()));
                                all_notes.extend(skipped);
                            }
                            if !errors.is_empty() {
                                all_notes.push(format!("Errors ({}):", errors.len()));
                                all_notes.extend(errors);
                            }
                            show_result_dialog(&window_c, "Cancelled", &with_log_path(&summary, &log), note.as_deref(), &all_notes);

                            return glib::ControlFlow::Break;
                        }
                    }
                }
                glib::ControlFlow::Continue
            });
        }
    });

    window.present();
}

// ── Helper: directory chooser row (editable) ──────────────────────────

fn dir_row_editable(label_text: &str) -> (GtkBox, Button, Entry) {
    let row = GtkBox::new(Orientation::Horizontal, 8);
    let label = Label::new(Some(label_text));
    label.set_width_chars(20);
    label.set_xalign(0.0);

    let entry = Entry::new();
    entry.set_hexpand(true);
    entry.set_placeholder_text(Some("Local path or host:/remote/path"));

    let btn = Button::with_label("Browse…");

    row.append(&label);
    row.append(&entry);
    row.append(&btn);

    (row, btn, entry)
}


/// Why a file was skipped when a different file with the same name was already
/// at the destination and Skip was chosen.
const DIFFERENT_VERSION: &str = "different version exists at destination";

/// After a move, a note for the result dialog about the files that were not
/// moved because a different file with the same name was already at the
/// destination and Skip was chosen: their source files are still in place.
fn kept_sources_note(do_move: bool, skipped: &[String]) -> Option<String> {
    let kept = skipped.iter().filter(|s| s.ends_with(DIFFERENT_VERSION)).count();
    if !do_move || kept == 0 {
        return None;
    }
    Some(format!(
        "{} file(s) were not moved, because a different file with the same name is already at the destination, so their source files have been kept. To move them, run the transfer again with Overwrite or Auto-rename selected.",
        kept
    ))
}

/// The summary text for the result dialog, with where the run's log was written.
fn with_log_path(summary: &str, log: &Option<String>) -> String {
    match log {
        Some(path) => format!("{}\n\nLog: {}", summary, path),
        None => summary.to_string(),
    }
}

// ── Helper: result dialog with scrollable error list ───────────────────

fn show_result_dialog(parent: &ApplicationWindow, title: &str, summary: &str, note: Option<&str>, errors: &[String]) {
    let dialog = Window::builder()
        .title(title)
        .modal(true)
        .transient_for(parent)
        .default_width(500)
        .default_height(if errors.is_empty() { 150 } else { 400 })
        .resizable(true)
        .build();

    let vbox = GtkBox::new(Orientation::Vertical, 12);
    vbox.set_margin_top(16);
    vbox.set_margin_bottom(16);
    vbox.set_margin_start(16);
    vbox.set_margin_end(16);

    // Summary label (large & bold)
    let summary_label = Label::new(None);
    summary_label.set_halign(Align::Start);
    summary_label.set_wrap(true);
    summary_label.set_markup(&format!("<big><b>{}</b></big>", glib::markup_escape_text(summary)));
    vbox.append(&summary_label);

    if let Some(note) = note {
        let note_label = Label::new(None);
        note_label.set_halign(Align::Start);
        note_label.set_xalign(0.0);
        note_label.set_wrap(true);
        note_label.set_markup(&format!("<b>Note:</b> {}", glib::markup_escape_text(note)));
        vbox.append(&note_label);
    }

    // Scrollable error list
    if !errors.is_empty() {
        let error_heading = Label::new(None);
        error_heading.set_halign(Align::Start);
        error_heading.set_markup(&format!("<b>{} error(s):</b>", errors.len()));
        vbox.append(&error_heading);

        let error_text = errors
            .iter()
            .enumerate()
            .map(|(i, e)| format!("{}. {}", i + 1, e))
            .collect::<Vec<_>>()
            .join("\n");

        let error_view = TextView::new();
        error_view.set_editable(false);
        error_view.set_cursor_visible(false);
        error_view.set_wrap_mode(WrapMode::WordChar);
        error_view.set_monospace(true);
        error_view.buffer().set_text(&error_text);

        let scroll = ScrolledWindow::builder()
            .child(&error_view)
            .min_content_height(150)
            .vexpand(true)
            .build();
        vbox.append(&scroll);
    }

    // OK button
    let btn_ok = Button::with_label("OK");
    btn_ok.add_css_class("suggested-action");
    btn_ok.set_halign(Align::End);
    let dialog_ref = dialog.clone();
    btn_ok.connect_clicked(move |_| {
        dialog_ref.close();
    });
    vbox.append(&btn_ok);

    dialog.set_child(Some(&vbox));
    dialog.present();
}

// ── Remote file browser ────────────────────────────────────────────────

/// Entry in a remote directory listing.
#[derive(Clone)]
struct RemoteEntry {
    name: String,
    is_dir: bool,
}

/// Resolve the SSH user's home directory on the remote host.
fn resolve_remote_home(host: &str) -> Result<String, String> {
    let ctl = [
        "-o", "ControlMaster=auto",
        "-o", "ControlPath=/tmp/kosmokopy_ssh_%h_%p_%r",
        "-o", "ControlPersist=60",
        "-o", "ConnectTimeout=10",
    ];
    let out = Command::new("ssh")
        .args(&ctl)
        .arg(host)
        .arg("echo $HOME")
        .output()
        .map_err(|e| format!("SSH failed: {}", e))?;
    if !out.status.success() {
        return Err("Could not resolve home directory".to_string());
    }
    let home = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if home.is_empty() {
        Err("Home directory is empty".to_string())
    } else {
        Ok(home)
    }
}

/// List the contents of a remote directory via SSH.
/// Returns a sorted vec of `RemoteEntry` (directories first, then files).
fn list_remote_dir(host: &str, path: &str) -> Result<Vec<RemoteEntry>, String> {
    let ctl = [
        "-o", "ControlMaster=auto",
        "-o", "ControlPath=/tmp/kosmokopy_ssh_%h_%p_%r",
        "-o", "ControlPersist=60",
        "-o", "ConnectTimeout=10",
    ];
    let clean_path = if path == "/" { "/".to_string() } else { path.trim_end_matches('/').to_string() };
    let cmd = format!(
        "command ls -1apL {} 2>/dev/null",
        shell_quote(&clean_path),
    );
    let out = Command::new("ssh")
        .args(&ctl)
        .arg(host)
        .arg(&cmd)
        .output()
        .map_err(|e| format!("SSH failed: {}", e))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Cannot list '{}': {}", path, stderr.trim()));
    }

    let mut dirs = Vec::new();
    let mut files = Vec::new();

    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let line = line.trim();
        if line.is_empty() || line == "./" {
            continue;
        }
        if line == "../" {
            continue; // Handled by the Up button
        }
        if line.ends_with('/') {
            dirs.push(RemoteEntry {
                name: line.trim_end_matches('/').to_string(),
                is_dir: true,
            });
        } else {
            files.push(RemoteEntry {
                name: line.to_string(),
                is_dir: false,
            });
        }
    }

    dirs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    dirs.append(&mut files);
    Ok(dirs)
}

/// Open a remote file browser dialog.
/// When the user selects a path, `on_select` is called with `"host:/selected/path"`.
fn show_remote_browser(
    parent: &ApplicationWindow,
    initial_text: &str,
    select_dirs_only: bool,
    on_select: impl Fn(String) + 'static,
) {
    // Parse any existing host:/path from the entry text
    let (initial_host, initial_path) = if let Some(pos) = initial_text.find(':') {
        let h = &initial_text[..pos];
        let p = &initial_text[pos + 1..];
        if !h.is_empty() && !h.contains('/') && !p.is_empty() {
            (h.to_string(), p.to_string())
        } else {
            (String::new(), "~".to_string())
        }
    } else {
        (String::new(), "~".to_string())
    };

    let dialog = Window::builder()
        .title("Browse Remote Location")
        .modal(true)
        .transient_for(parent)
        .default_width(520)
        .default_height(480)
        .resizable(true)
        .build();

    let vbox = GtkBox::new(Orientation::Vertical, 8);
    vbox.set_margin_top(12);
    vbox.set_margin_bottom(12);
    vbox.set_margin_start(12);
    vbox.set_margin_end(12);

    // ── Host row ──────────────────────────────────────────────────────
    let host_row = GtkBox::new(Orientation::Horizontal, 6);
    let host_label = Label::new(Some("Host:"));
    host_label.set_width_chars(6);
    host_label.set_xalign(0.0);
    let host_entry = Entry::new();
    host_entry.set_hexpand(true);
    host_entry.set_placeholder_text(Some("user@hostname"));
    host_entry.set_text(&initial_host);
    let btn_connect = Button::with_label("Connect");
    btn_connect.add_css_class("suggested-action");
    host_row.append(&host_label);
    host_row.append(&host_entry);
    host_row.append(&btn_connect);
    vbox.append(&host_row);

    // ── Path row ──────────────────────────────────────────────────────
    let path_row = GtkBox::new(Orientation::Horizontal, 6);
    let path_label = Label::new(Some("Path:"));
    path_label.set_width_chars(6);
    path_label.set_xalign(0.0);
    let path_entry = Entry::new();
    path_entry.set_hexpand(true);
    path_entry.set_text(&initial_path);
    let btn_up = Button::with_label("↑ Up");
    let btn_go = Button::with_label("Go");
    path_row.append(&path_label);
    path_row.append(&path_entry);
    path_row.append(&btn_up);
    path_row.append(&btn_go);
    vbox.append(&path_row);

    // ── Status label ──────────────────────────────────────────────────
    let status = Label::new(Some("Enter a host and click Connect."));
    status.set_halign(Align::Start);
    status.add_css_class("dim-label");
    vbox.append(&status);

    // ── File list ─────────────────────────────────────────────────────
    let listbox = ListBox::new();
    listbox.set_selection_mode(SelectionMode::Single);
    let scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .vexpand(true)
        .child(&listbox)
        .build();
    vbox.append(&scroll);

    // ── Action buttons ────────────────────────────────────────────────
    let btn_row = GtkBox::new(Orientation::Horizontal, 8);
    btn_row.set_halign(Align::End);
    let btn_cancel = Button::with_label("Cancel");
    let btn_select = Button::with_label("Select");
    btn_select.add_css_class("suggested-action");
    btn_select.set_sensitive(false);
    btn_row.append(&btn_cancel);
    btn_row.append(&btn_select);
    vbox.append(&btn_row);

    dialog.set_child(Some(&vbox));

    // ── Shared state ──────────────────────────────────────────────────
    // Entries is the listing for the current directory.
    let entries: Rc<RefCell<Vec<RemoteEntry>>> = Rc::new(RefCell::new(Vec::new()));
    // selected_path will hold the path the user ultimately wants.
    let selected_path: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    // ── Populate the listbox from a listing ───────────────────────────
    let populate: Rc<dyn Fn(String, String)> = Rc::new({
        let listbox = listbox.clone();
        let entries = entries.clone();
        let status = status.clone();
        let btn_select = btn_select.clone();
        let path_entry = path_entry.clone();
        let selected_path = selected_path.clone();
        move |host: String, path: String| {
            // Clear existing rows
            while let Some(row) = listbox.row_at_index(0) {
                listbox.remove(&row);
            }
            entries.borrow_mut().clear();
            btn_select.set_sensitive(false);
            *selected_path.borrow_mut() = None;

            status.set_text("Loading…");

            // Spawn thread for SSH listing, poll result on main loop
            // The channel now also returns the (possibly resolved) path so
            // we can update the path bar when "~" is expanded.
            let (tx, rx) = mpsc::channel::<(String, Result<Vec<RemoteEntry>, String>)>();
            let host_c = host.clone();
            let path_c = path.clone();
            thread::spawn(move || {
                // Resolve "~" or paths starting with "~/" to an absolute path.
                let resolved = if path_c == "~" || path_c.starts_with("~/") {
                    match resolve_remote_home(&host_c) {
                        Ok(home) => {
                            if path_c == "~" {
                                home
                            } else {
                                format!("{}/{}", home, &path_c[2..])
                            }
                        }
                        Err(e) => {
                            let _ = tx.send((path_c, Err(e)));
                            return;
                        }
                    }
                } else {
                    path_c
                };
                let result = list_remote_dir(&host_c, &resolved);
                let _ = tx.send((resolved, result));
            });

            let listbox_c = listbox.clone();
            let entries_c = entries.clone();
            let status_c = status.clone();
            let btn_select_c = btn_select.clone();
            let path_entry_c = path_entry.clone();
            let selected_path_c = selected_path.clone();
            glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
                match rx.try_recv() {
                    Ok((resolved_path, result)) => {
                        // Update the path bar to the resolved absolute path
                        path_entry_c.set_text(&resolved_path);
                        match result {
                            Ok(listing) => {
                                let count = listing.len();
                                for entry in &listing {
                                    let row_box = GtkBox::new(Orientation::Horizontal, 8);
                                    row_box.set_margin_top(2);
                                    row_box.set_margin_bottom(2);
                                    row_box.set_margin_start(6);
                                    row_box.set_margin_end(6);

                                    let icon = Label::new(Some(
                                        if entry.is_dir { "📁" } else { "📄" },
                                    ));
                                    let name_label = Label::new(Some(&entry.name));
                                    name_label.set_halign(Align::Start);
                                    name_label.set_hexpand(true);

                                    if entry.is_dir {
                                        name_label.set_markup(&format!(
                                            "<b>{}</b>",
                                            glib::markup_escape_text(&entry.name)
                                        ));
                                    }

                                    row_box.append(&icon);
                                    row_box.append(&name_label);
                                    listbox_c.append(&row_box);
                                }
                                *entries_c.borrow_mut() = listing;

                                let dir_count =
                                    entries_c.borrow().iter().filter(|e| e.is_dir).count();
                                let file_count = count - dir_count;
                                status_c.set_text(&format!(
                                    "{} — {} folder(s), {} file(s)",
                                    path_entry_c.text(),
                                    dir_count,
                                    file_count,
                                ));

                                // Always allow selecting the current directory
                                // (for source browse this selects the folder as source;
                                //  for destination browse this selects the folder as target).
                                btn_select_c.set_sensitive(true);
                                *selected_path_c.borrow_mut() =
                                    Some(path_entry_c.text().to_string());
                            }
                            Err(e) => {
                                status_c.set_text(&format!("Error: {}", e));
                            }
                        }
                        glib::ControlFlow::Break
                    }
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        status_c.set_text("Error: listing thread terminated unexpectedly");
                        glib::ControlFlow::Break
                    }
                }
            });
        }
    });

    // ── Connect button ────────────────────────────────────────────────
    {
        let populate = populate.clone();
        let host_entry = host_entry.clone();
        let path_entry = path_entry.clone();
        btn_connect.connect_clicked(move |_| {
            let host = host_entry.text().to_string().trim().to_string();
            if host.is_empty() {
                return;
            }
            let path = path_entry.text().to_string().trim().to_string();
            let path = if path.is_empty() { "~".to_string() } else { path };
            populate(host, path);
        });
    }

    // ── Go button (navigate to typed path) ────────────────────────────
    {
        let populate = populate.clone();
        let host_entry = host_entry.clone();
        let path_entry = path_entry.clone();
        btn_go.connect_clicked(move |_| {
            let host = host_entry.text().to_string().trim().to_string();
            if host.is_empty() {
                return;
            }
            let path = path_entry.text().to_string().trim().to_string();
            let path = if path.is_empty() { "~".to_string() } else { path };
            populate(host, path);
        });
    }

    // ── Up button ─────────────────────────────────────────────────────
    {
        let populate = populate.clone();
        let host_entry = host_entry.clone();
        let path_entry = path_entry.clone();
        btn_up.connect_clicked(move |_| {
            let host = host_entry.text().to_string().trim().to_string();
            if host.is_empty() {
                return;
            }
            let current = path_entry.text().to_string();
            let parent = Path::new(&current)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| "/".to_string());
            let parent = if parent.is_empty() { "/".to_string() } else { parent };
            path_entry.set_text(&parent);
            populate(host, parent);
        });
    }

    // ── Double-click on a row → navigate into directory ───────────────
    {
        let populate = populate.clone();
        let host_entry = host_entry.clone();
        let path_entry = path_entry.clone();
        let entries = entries.clone();
        let selected_path = selected_path.clone();
        let btn_select = btn_select.clone();
        listbox.connect_row_activated(move |_, row| {
            let idx = row.index() as usize;
            // Clone the entry data we need, then drop the borrow BEFORE
            // calling populate (which takes a mutable borrow on entries).
            let entry_snapshot = {
                let ents = entries.borrow();
                ents.get(idx).cloned()
            };
            if let Some(entry) = entry_snapshot {
                if entry.is_dir {
                    let host = host_entry.text().to_string().trim().to_string();
                    let current = path_entry.text().to_string();
                    let new_path = format!(
                        "{}/{}",
                        current.trim_end_matches('/'),
                        entry.name
                    );
                    path_entry.set_text(&new_path);
                    populate(host, new_path);
                } else if !select_dirs_only {
                    // File selected — set and enable
                    let current = path_entry.text().to_string();
                    let file_path = format!(
                        "{}/{}",
                        current.trim_end_matches('/'),
                        entry.name,
                    );
                    *selected_path.borrow_mut() = Some(file_path);
                    btn_select.set_sensitive(true);
                }
            }
        });
    }

    // ── Single click on a row → highlight / update selected_path ──────
    {
        let entries = entries.clone();
        let path_entry = path_entry.clone();
        let selected_path = selected_path.clone();
        let btn_select = btn_select.clone();
        listbox.connect_row_selected(move |_, row| {
            if let Some(row) = row {
                let idx = row.index() as usize;
                let entry_snapshot = {
                    let ents = entries.borrow();
                    ents.get(idx).cloned()
                };
                if let Some(entry) = entry_snapshot {
                    let current = path_entry.text().to_string();
                    if entry.is_dir {
                        let dir_path = format!(
                            "{}/{}",
                            current.trim_end_matches('/'),
                            entry.name,
                        );
                        *selected_path.borrow_mut() = Some(dir_path);
                        btn_select.set_sensitive(true);
                    } else if !select_dirs_only {
                        let file_path = format!(
                            "{}/{}",
                            current.trim_end_matches('/'),
                            entry.name,
                        );
                        *selected_path.borrow_mut() = Some(file_path);
                        btn_select.set_sensitive(true);
                    }
                }
            }
        });
    }

    // ── Cancel button ─────────────────────────────────────────────────
    {
        let dialog = dialog.clone();
        btn_cancel.connect_clicked(move |_| {
            dialog.close();
        });
    }

    // ── Select button ─────────────────────────────────────────────────
    {
        let dialog = dialog.clone();
        let host_entry = host_entry.clone();
        let path_entry = path_entry.clone();
        let selected_path = selected_path.clone();
        btn_select.connect_clicked(move |_| {
            let host = host_entry.text().to_string().trim().to_string();
            let path = selected_path
                .borrow()
                .clone()
                .unwrap_or_else(|| path_entry.text().to_string());
            if !host.is_empty() && !path.is_empty() {
                on_select(format!("{}:{}", host, path));
            }
            dialog.close();
        });
    }

    // ── Enter key in path entry → Go ──────────────────────────────────
    {
        let populate = populate.clone();
        let host_entry = host_entry.clone();
        let path_entry_c = path_entry.clone();
        path_entry.connect_activate(move |_| {
            let host = host_entry.text().to_string().trim().to_string();
            if host.is_empty() {
                return;
            }
            let path = path_entry_c.text().to_string().trim().to_string();
            let path = if path.is_empty() { "/".to_string() } else { path };
            populate(host, path);
        });
    }

    // ── Enter key in host entry → Connect ─────────────────────────────
    {
        let populate = populate.clone();
        let host_entry_c = host_entry.clone();
        let path_entry = path_entry.clone();
        host_entry.connect_activate(move |_| {
            let host = host_entry_c.text().to_string().trim().to_string();
            if host.is_empty() {
                return;
            }
            let path = path_entry.text().to_string().trim().to_string();
            let path = if path.is_empty() { "/".to_string() } else { path };
            populate(host, path);
        });
    }

    // Auto-connect if host was pre-filled
    if !initial_host.is_empty() {
        let populate = populate.clone();
        let host = initial_host.clone();
        let path = initial_path.clone();
        glib::idle_add_local_once(move || {
            populate(host, path);
        });
    }

    dialog.present();
}

// ── Helper: open folder picker ─────────────────────────────────────────

fn pick_folder(window: &ApplicationWindow, target_entry: Entry) {
    let dialog = FileDialog::builder()
        .title("Select folder")
        .modal(true)
        .build();

    dialog.select_folder(Some(window), gtk4::gio::Cancellable::NONE, move |result| {
        if let Ok(file) = result {
            if let Some(path) = file.path() {
                target_entry.set_text(&path.to_string_lossy());
            }
        }
    });
}

// ── Helper: refresh the exclusion display ──────────────────────────────

fn refresh_exclusion_view(view: &TextView, items: &[String]) {
    let display: Vec<String> = items
        .iter()
        .map(|item| {
            if item.starts_with("~/") {
                // Wildcard directory pattern
                format!("{}/ (dir pattern)", &item[1..])
            } else if item.starts_with('~') {
                // Wildcard file pattern
                format!("{} (file pattern)", &item[1..])
            } else if item.starts_with('/') {
                format!("{}/ (recursive)", item)
            } else {
                item.clone()
            }
        })
        .collect();
    view.buffer().set_text(&display.join("\n"));
}

// ── Destination parsing ─────────────────────────────────────────────────

/// Parse "host:/path" → (Some(host), path).  Plain paths → (None, path).
fn parse_destination(dst: &str) -> (Option<String>, String) {
    if let Some(pos) = dst.find(':') {
        let host = &dst[..pos];
        let path = &dst[pos + 1..];
        // Only treat as remote if host has no slashes and path is non-empty
        if !host.is_empty() && !host.contains('/') && !path.is_empty() {
            return (Some(host.to_string()), path.to_string());
        }
    }
    (None, dst.to_string())
}

/// Shell-escape a string with single quotes (for ssh remote commands).
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Escape a remote path for rsync's `host:path` syntax.
///
/// rsync passes the path portion of `host:path` through the remote shell,
/// so characters like spaces, parentheses, and other shell metacharacters
/// must be backslash-escaped.  This avoids needing `--protect-args` which
/// is not supported by macOS's bundled openrsync.
fn rsync_escape_remote(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 16);
    for ch in path.chars() {
        match ch {
            ' ' | '(' | ')' | '\'' | '"' | '&' | ';' | '|' | '$' | '`'
            | '!' | '#' | '*' | '?' | '[' | ']' | '{' | '}' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Find a unique local path by appending "_1", "_2", etc. before the extension.
fn find_unique_local_path(original: &Path) -> PathBuf {
    let parent = original.parent().unwrap_or_else(|| Path::new("."));
    let stem = original.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let ext = original.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut n = 1u32;
    loop {
        let candidate = parent.join(format!("{}_{}{}", stem, n, ext));
        if !candidate.exists() {
            return candidate;
        }
        n += 1;
    }
}

/// Find a unique remote path by appending "_1", "_2", etc. before the extension.
/// Checks existence via SSH.
#[allow(dead_code)]
fn find_unique_remote_path(
    original: &str,
    host: &str,
    ctl: &[&str],
) -> String {
    let path = Path::new(original);
    let parent = path.parent().unwrap_or_else(|| Path::new(".")).to_string_lossy().to_string();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut n = 1u32;
    loop {
        let candidate = format!("{}/{}_{}{}", parent, stem, n, ext);
        let check = Command::new("ssh")
            .args(ctl)
            .arg(host)
            .arg(format!("test -e {}", shell_quote(&candidate)))
            .status();
        match check {
            Ok(s) if s.success() => {
                // exists, try next number
                n += 1;
            }
            _ => return candidate,
        }
    }
}

/// Find a unique remote path using the pre-fetched set of existing files.
fn find_unique_remote_path_from_set(
    original: &str,
    existing: &HashSet<String>,
) -> String {
    let path = Path::new(original);
    let parent = path.parent().unwrap_or_else(|| Path::new(".")).to_string_lossy().to_string();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut n = 1u32;
    loop {
        let candidate = format!("{}/{}_{}{}", parent, stem, n, ext);
        if !existing.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Strip spaces from path components beyond the base destination directory.
fn strip_spaces_from_path(base: &Path, full: &Path) -> PathBuf {
    match full.strip_prefix(base) {
        Ok(rel) => {
            let cleaned: PathBuf = rel
                .components()
                .map(|c| {
                    let s = c.as_os_str().to_string_lossy();
                    std::ffi::OsString::from(s.replace(' ', ""))
                })
                .collect();
            base.join(cleaned)
        }
        Err(_) => full.to_path_buf(),
    }
}

// ── Wildcard pattern matching ──────────────────────────────────────────

/// Match a name against a pattern that may contain `*` (any chars) and `?`
/// (single char) wildcards.  Matching is case-insensitive and only ever
/// applied to a single path component (file or directory name).
fn wildcard_matches(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    wildcard_match_inner(&p, &n)
}

fn wildcard_match_inner(pattern: &[char], name: &[char]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some('*'), _) => {
            // '*' matches zero or more characters
            wildcard_match_inner(&pattern[1..], name)
                || (!name.is_empty() && wildcard_match_inner(pattern, &name[1..]))
        }
        (Some('?'), Some(_)) => wildcard_match_inner(&pattern[1..], &name[1..]),
        (Some(pc), Some(nc)) if *pc == *nc => wildcard_match_inner(&pattern[1..], &name[1..]),
        _ => false,
    }
}

// -- Exclusion patterns -----------------------------------------------------

/// The exclusion patterns, sorted by kind. "/name" excludes folders with that
/// exact name, "name" excludes files with that exact name, "~/pattern"
/// excludes folders whose names match a wildcard pattern, and "~pattern"
/// excludes files whose names match one.
struct Exclusions {
    dirs: HashSet<String>,
    files: HashSet<String>,
    wildcard_dirs: Vec<String>,
    wildcard_files: Vec<String>,
}

impl Exclusions {
    fn parse(patterns: &[String]) -> Self {
        Exclusions {
            dirs: patterns
                .iter()
                .filter(|p| p.starts_with('/') && !p.starts_with("~/"))
                .map(|p| p.trim_start_matches('/').to_string())
                .collect(),
            files: patterns
                .iter()
                .filter(|p| !p.starts_with('/') && !p.starts_with('~'))
                .cloned()
                .collect(),
            wildcard_dirs: patterns
                .iter()
                .filter(|p| p.starts_with("~/"))
                .map(|p| p[2..].to_string())
                .collect(),
            wildcard_files: patterns
                .iter()
                .filter(|p| p.starts_with('~') && !p.starts_with("~/"))
                .map(|p| p[1..].to_string())
                .collect(),
        }
    }

    fn dir_excluded(&self, name: &str) -> bool {
        self.dirs.contains(name) || self.wildcard_dirs.iter().any(|pat| wildcard_matches(pat, name))
    }

    fn file_excluded(&self, name: &str) -> bool {
        self.files.contains(name) || self.wildcard_files.iter().any(|pat| wildcard_matches(pat, name))
    }
}

// -- Collecting the source files ----------------------------------------------

/// The files a run will transfer, and the files and folders the exclusion
/// patterns left out (as paths, so the log can name them).
struct Collected<T> {
    files: Vec<T>,
    excluded_files: Vec<String>,
    excluded_dirs: Vec<String>,
}

fn collect_files(source: &SourceSelection, patterns: &[String]) -> Result<Collected<PathBuf>, String> {
    match source {
        SourceSelection::None => Err("No source selected.".to_string()),
        SourceSelection::Remote(_, _) => Err("Remote source uses its own file listing.".to_string()),
        SourceSelection::Files(paths) => Ok(Collected {
            files: paths.clone(),
            excluded_files: Vec::new(),
            excluded_dirs: Vec::new(),
        }),
        SourceSelection::Directory(src_dir) => {
            let exclusions = Exclusions::parse(patterns);
            let excluded_dirs = RefCell::new(Vec::new());
            let mut files = Vec::new();
            let mut excluded_files = Vec::new();
            let walker = WalkDir::new(src_dir).into_iter().filter_entry(|e| {
                if e.path() == src_dir.as_path() || !e.file_type().is_dir() {
                    return true;
                }
                if exclusions.dir_excluded(&e.file_name().to_string_lossy()) {
                    excluded_dirs.borrow_mut().push(e.path().display().to_string());
                    return false;
                }
                true
            });
            for entry in walker.flatten() {
                if !entry.file_type().is_file() {
                    continue;
                }
                if exclusions.file_excluded(&entry.file_name().to_string_lossy()) {
                    excluded_files.push(entry.path().display().to_string());
                } else {
                    files.push(entry.into_path());
                }
            }
            Ok(Collected {
                files,
                excluded_files,
                excluded_dirs: excluded_dirs.into_inner(),
            })
        }
    }
}

/// List the files under `remote_base` on a remote host, leaving out the
/// excluded ones. Paths are full remote paths, without the host.
fn collect_remote_files(host: &str, remote_base: &str, patterns: &[String]) -> Result<Collected<String>, String> {
    let out = Command::new("ssh")
        .args(SSH_CTL)
        .arg(host)
        .arg(format!("find {} -type f 2>/dev/null", shell_quote(remote_base)))
        .output()
        .map_err(|e| format!("Failed to list remote files: {}", e))?;

    if !out.status.success() {
        return Err(format!(
            "Failed to list remote files: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let exclusions = Exclusions::parse(patterns);
    let base = remote_base.trim_end_matches('/');
    let base_slash = format!("{}/", base);
    let mut collected = Collected {
        files: Vec::new(),
        excluded_files: Vec::new(),
        excluded_dirs: Vec::new(),
    };
    let mut seen_dirs: HashSet<String> = HashSet::new();

    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        // Path relative to the source folder; a single-file source is just its name.
        let rel = if let Some(stripped) = line.strip_prefix(&base_slash) {
            stripped
        } else if line == remote_base || line == base {
            match Path::new(line).file_name() {
                Some(name) => name.to_str().unwrap_or(line),
                None => continue,
            }
        } else {
            continue;
        };

        // An excluded folder anywhere above the file leaves the file out with it.
        let parts: Vec<&str> = rel.split('/').collect();
        let folders = &parts[..parts.len().saturating_sub(1)];
        if let Some(i) = folders.iter().position(|part| exclusions.dir_excluded(part)) {
            let dir = format!("{}{}", base_slash, parts[..=i].join("/"));
            if seen_dirs.insert(dir.clone()) {
                collected.excluded_dirs.push(dir);
            }
            continue;
        }

        if exclusions.file_excluded(parts.last().copied().unwrap_or("")) {
            collected.excluded_files.push(line.to_string());
            continue;
        }

        collected.files.push(line.to_string());
    }

    Ok(collected)
}

// -- Transfer log -------------------------------------------------------------
//
// Every run writes a log file: one JSON object per line, each written as soon
// as the event happens, so the file is complete up to the moment a run stops
// for whatever reason. The first line records the settings; then come one line
// for each excluded file or folder and one line for each source file (what
// happened to it and where it went); the last line records the totals and how
// the run ended. TransferLog is also the only place that counts outcomes, so
// the totals shown in the window or printed by the command line always agree
// with the log.

/// What happened to one source file, for the log.
#[derive(Default)]
struct FileEvent {
    source: String,
    destination: Option<String>,
    size: Option<u64>,
    sha256: Option<String>,
    renamed_from: Option<String>,
    replaced_existing: bool,
    moved: bool,
    note: Option<String>,
}

impl FileEvent {
    fn new(source: String) -> Self {
        FileEvent { source, ..Default::default() }
    }
    fn to(mut self, destination: String) -> Self {
        self.destination = Some(destination);
        self
    }
    fn size(mut self, size: Option<u64>) -> Self {
        self.size = size;
        self
    }
    fn sha256(mut self, hash: String) -> Self {
        self.sha256 = Some(hash);
        self
    }
    fn renamed_from(mut self, original: String) -> Self {
        self.renamed_from = Some(original);
        self
    }
    fn replaced_existing(mut self) -> Self {
        self.replaced_existing = true;
        self
    }
    fn moved(mut self) -> Self {
        self.moved = true;
        self
    }
    fn note(mut self, note: &str) -> Self {
        self.note = Some(note.to_string());
        self
    }
}

/// Numbers the runs started by this process, so two runs started in the same
/// second still get separate log files.
static RUN_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Counts every outcome of a run, writes it to the run's log file and sends
/// progress and the final result to the window or the command line.
struct TransferLog {
    tx: mpsc::Sender<WorkerMsg>,
    file: Option<fs::File>,
    path: Option<PathBuf>,
    run_id: String,
    copied: usize,
    skipped: Vec<String>,
    errors: Vec<String>,
    excluded_files: usize,
    excluded_dirs: usize,
    write_error: Option<String>,
    ended: bool,
}

impl TransferLog {
    /// Create the run's log file in `dir` and write the line recording the settings.
    fn start(dir: &Path, job: &TransferJob, interface: &str, tx: mpsc::Sender<WorkerMsg>) -> std::io::Result<TransferLog> {
        fs::create_dir_all(dir)?;
        let run_id = format!(
            "{}_{}_{}",
            file_stamp(SystemTime::now()),
            std::process::id(),
            RUN_COUNTER.fetch_add(1, Ordering::SeqCst) + 1
        );
        let path = dir.join(format!("kosmokopy_{}.jsonl", run_id));
        let file = fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        let mut rec = TransferLog {
            tx,
            file: Some(file),
            path: Some(path),
            run_id,
            copied: 0,
            skipped: Vec::new(),
            errors: Vec::new(),
            excluded_files: 0,
            excluded_dirs: 0,
            write_error: None,
            ended: false,
        };

        let s = job.settings;
        let mut line = rec.line("run_started");
        line.text("kosmokopy_version", env!("CARGO_PKG_VERSION"))
            .text("interface", interface)
            .text("machine", &machine_name())
            .text("user", &std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_default());
        match &job.source {
            SourceSelection::Files(paths) => {
                let names: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                line.list("source_files", &names);
            }
            SourceSelection::Directory(p) => {
                line.text("source", &p.display().to_string());
            }
            SourceSelection::Remote(host, p) => {
                line.text("source", &remote_label(host, p));
            }
            SourceSelection::None => {
                line.text("source", "");
            }
        }
        line.text("destination", &job.destination)
            .text("operation", if s.do_move { "move" } else { "copy" })
            .text("method", match s.method {
                TransferMethod::Standard => "standard",
                TransferMethod::Rsync => "rsync",
            })
            .text("mode", match s.transfer_mode {
                TransferMode::FoldersAndFiles => "folders and files",
                TransferMode::FilesOnly => "files only",
            })
            .text("if_file_exists", match s.conflict_mode {
                ConflictMode::Skip => "skip",
                ConflictMode::Overwrite => "overwrite",
                ConflictMode::Rename => "rename",
            })
            .flag("strip_spaces", s.strip_spaces)
            .flag("resume", s.method == TransferMethod::Rsync && s.resume)
            .list("exclusions", &job.patterns);
        rec.write(line);

        if let Some(e) = rec.write_error.take() {
            // The file exists but cannot be written, so there is nothing to close.
            rec.ended = true;
            return Err(std::io::Error::other(e));
        }
        Ok(rec)
    }

    fn log_path(&self) -> Option<String> {
        self.path.as_ref().map(|p| p.display().to_string())
    }

    /// Start a log line with the fields every line has.
    fn line(&self, event: &str) -> JsonLine {
        let mut l = JsonLine::new();
        l.text("time", &iso_utc(SystemTime::now()))
            .text("run", &self.run_id)
            .text("event", event);
        l
    }

    fn write(&mut self, line: JsonLine) {
        let mut text = line.finish();
        text.push('\n');
        if let Some(f) = self.file.as_mut() {
            if let Err(e) = f.write_all(text.as_bytes()) {
                if self.write_error.is_none() {
                    self.write_error = Some(e.to_string());
                }
            }
        }
    }

    fn progress(&self, done: usize, total: usize, file: &str) {
        let _ = self.tx.send(WorkerMsg::Progress {
            done,
            total,
            file: file.to_string(),
        });
    }

    /// Record the files and folders the exclusion patterns left out.
    fn excluded(&mut self, files: &[String], dirs: &[String]) {
        for (kind, paths) in [("folder", dirs), ("file", files)] {
            for p in paths {
                let mut l = self.line("excluded");
                l.text("kind", kind).text("path", p);
                self.write(l);
            }
        }
        self.excluded_files += files.len();
        self.excluded_dirs += dirs.len();
    }

    fn file_line(&mut self, outcome: &str, ev: &FileEvent, reason: Option<&str>) {
        let mut l = self.line("file");
        l.text("outcome", outcome).text("source", &ev.source);
        if let Some(d) = &ev.destination {
            l.text("destination", d);
        }
        if let Some(r) = &ev.renamed_from {
            l.text("renamed_from", r);
        }
        if ev.replaced_existing {
            l.flag("replaced_existing", true);
        }
        if let Some(n) = ev.size {
            l.number("size", n);
        }
        if let Some(h) = &ev.sha256 {
            l.text("sha256", h);
        }
        if let Some(n) = &ev.note {
            l.text("note", n);
        }
        if let Some(r) = reason {
            l.text("reason", r);
        }
        self.write(l);
    }

    /// The file reached its destination and was checked; in move mode the
    /// source was also deleted.
    fn copied(&mut self, ev: FileEvent) {
        self.copied += 1;
        self.file_line(if ev.moved { "moved" } else { "copied" }, &ev, None);
    }

    /// Move mode: the file reached its destination and was checked, but the
    /// source could not be deleted. Counts as copied and as an error.
    fn copied_but_source_kept(&mut self, ev: FileEvent, reason: impl AsRef<str>) {
        let reason = reason.as_ref();
        self.copied += 1;
        self.file_line("copied", &ev, Some(reason));
        self.errors.push(format!("{}: {}", ev.source, reason));
    }

    fn skipped(&mut self, ev: FileEvent, reason: impl AsRef<str>) {
        let reason = reason.as_ref();
        self.file_line("skipped", &ev, Some(reason));
        self.skipped.push(format!("{}: {}", ev.source, reason));
    }

    fn failed(&mut self, ev: FileEvent, reason: impl AsRef<str>) {
        let reason = reason.as_ref();
        self.file_line("failed", &ev, Some(reason));
        self.errors.push(format!("{}: {}", ev.source, reason));
    }

    /// Checked before each file: ends the run if the user cancelled it or the
    /// log can no longer be written.
    fn stop_requested(&mut self, cancel_flag: &AtomicBool) -> bool {
        if let Some(e) = self.write_error.clone() {
            self.fail_run(format!(
                "Stopped because the transfer log could not be written ({}). {} file(s) had been transferred.",
                e, self.copied
            ));
            return true;
        }
        if cancel_flag.load(Ordering::SeqCst) {
            self.cancel();
            return true;
        }
        false
    }

    fn end_line(&mut self, status: &str, message: Option<&str>) {
        let mut l = self.line("run_ended");
        l.text("status", status)
            .number("copied", self.copied as u64)
            .number("skipped", self.skipped.len() as u64)
            .number("errors", self.errors.len() as u64)
            .number("excluded_files", self.excluded_files as u64)
            .number("excluded_dirs", self.excluded_dirs as u64);
        if let Some(m) = message {
            l.text("message", m);
        }
        self.write(l);
        if let Some(f) = self.file.as_mut() {
            let _ = f.sync_all();
        }
        self.ended = true;
    }

    fn summary(&mut self) -> RunSummary {
        RunSummary {
            copied: self.copied,
            skipped: std::mem::take(&mut self.skipped),
            excluded_files: self.excluded_files,
            excluded_dirs: self.excluded_dirs,
            errors: std::mem::take(&mut self.errors),
            log: self.log_path(),
        }
    }

    fn finish(&mut self) {
        self.end_line("finished", None);
        let summary = self.summary();
        let _ = self.tx.send(WorkerMsg::Finished(summary));
    }

    fn cancel(&mut self) {
        self.cancel_because(None);
    }

    fn cancel_because(&mut self, message: Option<&str>) {
        self.end_line("cancelled", message);
        let summary = self.summary();
        let _ = self.tx.send(WorkerMsg::Cancelled(summary));
    }

    /// The resume test failed: record why, and whether the run went on without resuming.
    fn resume_unavailable(&mut self, reason: &str, continued: bool) {
        let mut l = self.line("resume_unavailable");
        l.text("reason", reason).flag("continued", continued);
        self.write(l);
    }

    /// End the run with an error that stopped it as a whole (not one file).
    fn fail_run(&mut self, message: String) {
        self.end_line("error", Some(&message));
        let log = self.log_path();
        let _ = self.tx.send(WorkerMsg::Error { message, log });
    }

    fn end_if_still_open(&mut self) {
        if !self.ended {
            self.fail_run("The transfer stopped without reporting a result.".to_string());
        }
    }
}

impl Drop for TransferLog {
    /// If the run is abandoned without ending (a panic, for example), the log
    /// still gets a last line saying so.
    fn drop(&mut self) {
        if !self.ended {
            self.end_line("interrupted", Some("the program stopped before the run finished"));
        }
    }
}

/// Builds one JSON object on a single line.
struct JsonLine(String);

impl JsonLine {
    fn new() -> Self {
        JsonLine(String::from("{"))
    }

    fn key(&mut self, key: &str) {
        if self.0.len() > 1 {
            self.0.push(',');
        }
        push_json_string(&mut self.0, key);
        self.0.push(':');
    }

    fn text(&mut self, key: &str, value: &str) -> &mut Self {
        self.key(key);
        push_json_string(&mut self.0, value);
        self
    }

    fn text_or_null(&mut self, key: &str, value: Option<&str>) -> &mut Self {
        match value {
            Some(v) => self.text(key, v),
            None => {
                self.key(key);
                self.0.push_str("null");
                self
            }
        }
    }

    fn number(&mut self, key: &str, value: u64) -> &mut Self {
        self.key(key);
        self.0.push_str(&value.to_string());
        self
    }

    fn flag(&mut self, key: &str, value: bool) -> &mut Self {
        self.key(key);
        self.0.push_str(if value { "true" } else { "false" });
        self
    }

    fn list(&mut self, key: &str, values: &[String]) -> &mut Self {
        self.key(key);
        self.0.push('[');
        for (i, v) in values.iter().enumerate() {
            if i > 0 {
                self.0.push(',');
            }
            push_json_string(&mut self.0, v);
        }
        self.0.push(']');
        self
    }

    fn finish(mut self) -> String {
        self.0.push('}');
        self.0
    }
}

/// Append `s` to `out` as a quoted JSON string.
fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Turn a count of days since 1970-01-01 into (year, month, day) in the
/// Gregorian calendar. This is Howard Hinnant's "civil_from_days" algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

/// (year, month, day, hour, minute, second, millisecond) in UTC.
fn utc_parts(t: SystemTime) -> (i64, u32, u32, u32, u32, u32, u32) {
    let since = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs() as i64;
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    (
        year,
        month,
        day,
        (rem / 3_600) as u32,
        ((rem % 3_600) / 60) as u32,
        (rem % 60) as u32,
        since.subsec_millis(),
    )
}

/// UTC time for log lines, for example 2026-12-14T13:45:02.123Z.
fn iso_utc(t: SystemTime) -> String {
    let (y, mo, d, h, mi, s, ms) = utc_parts(t);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", y, mo, d, h, mi, s, ms)
}

/// UTC time for log file names, for example 2026-12-14_134502Z.
fn file_stamp(t: SystemTime) -> String {
    let (y, mo, d, h, mi, s, _) = utc_parts(t);
    format!("{:04}-{:02}-{:02}_{:02}{:02}{:02}Z", y, mo, d, h, mi, s)
}

/// Where run logs are kept: the folder named by KOSMOKOPY_LOG_DIR if it is
/// set; otherwise ~/Library/Logs/Kosmokopy on macOS, and
/// $XDG_STATE_HOME/kosmokopy (normally ~/.local/state/kosmokopy) elsewhere.
fn transfer_log_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("KOSMOKOPY_LOG_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    if cfg!(target_os = "macos") {
        home.join("Library").join("Logs").join("Kosmokopy")
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("state"))
            .join("kosmokopy")
    }
}

fn machine_name() -> String {
    Command::new("hostname")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "unknown".to_string())
}

// -- Small helpers used by the transfers -------------------------------------

/// Options for every ssh, scp and rsync call: reuse one connection per host.
const SSH_CTL: [&str; 6] = [
    "-o", "ControlMaster=auto",
    "-o", "ControlPath=/tmp/kosmokopy_ssh_%h_%p_%r",
    "-o", "ControlPersist=60",
];

/// Where rsync keeps a partly copied file when "Resume interrupted transfers"
/// is chosen: a folder beside the file's destination. The next run that copies
/// the same file finds it there and sends only the rest; rsync deletes it once
/// the file is complete.
const PARTIAL_DIR: &str = ".rsync-partial";
const PARTIAL_DIR_ARG: &str = "--partial-dir=.rsync-partial";

/// The same options as one command, for rsync's -e.
const RSYNC_SSH: &str =
    "ssh -o ControlMaster=auto -o ControlPath=/tmp/kosmokopy_ssh_%h_%p_%r -o ControlPersist=60";

fn remote_label(host: &str, path: &str) -> String {
    format!("{}:{}", host, path)
}

fn remote_labels(host: &str, paths: &[String]) -> Vec<String> {
    paths.iter().map(|p| remote_label(host, p)).collect()
}

fn file_size(path: &Path) -> Option<u64> {
    fs::metadata(path).ok().map(|m| m.len())
}

fn ssh_check(host: &str) -> Result<(), String> {
    match Command::new("ssh").args(SSH_CTL).args([host, "echo ok"]).output() {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(format!(
            "SSH connection to '{}' failed: {}",
            host,
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Err(e) => Err(format!("Could not run ssh: {}", e)),
    }
}

fn rsync_check() -> Result<(), String> {
    match Command::new("rsync").arg("--version").output() {
        Ok(o) if o.status.success() => Ok(()),
        _ => Err("rsync is not installed or not found in PATH".to_string()),
    }
}

/// Create these folders on a remote host, in one ssh call.
fn remote_mkdirs(host: &str, dirs: &HashSet<String>) -> Result<(), String> {
    let quoted: Vec<String> = dirs.iter().map(|d| shell_quote(d)).collect();
    match Command::new("ssh")
        .args(SSH_CTL)
        .arg(host)
        .arg(format!("mkdir -p {}", quoted.join(" ")))
        .output()
    {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// Every file already under `base` on a remote host. The routines that copy
/// to a remote host add each file they write to this set, so a later file in
/// the same run with the same destination path is treated as a clash.
fn remote_existing_files(host: &str, base: &str) -> HashSet<String> {
    match Command::new("ssh")
        .args(SSH_CTL)
        .arg(host)
        .arg(format!("find {} -type f 2>/dev/null", shell_quote(base)))
        .output()
    {
        Ok(o) => String::from_utf8_lossy(&o.stdout).lines().map(|l| l.to_string()).collect(),
        Err(_) => HashSet::new(),
    }
}

/// Delete a source file on a remote host, for a move.
fn delete_remote_source(host: &str, path: &str) -> Result<(), String> {
    if ssh_rm(host, path) {
        Ok(())
    } else {
        Err(format!("could not delete it on {}", host))
    }
}

/// Delete one file on a remote host; true if that worked.
fn ssh_rm(host: &str, path: &str) -> bool {
    matches!(
        Command::new("ssh")
            .args(SSH_CTL)
            .arg(host)
            .arg(format!("rm -f {}", shell_quote(path)))
            .status(),
        Ok(s) if s.success()
    )
}

/// Test, with a small file, that rsync keeps and reuses partly copied files on
/// this machine and both ways between this machine and each remote host. Each
/// test puts the first part of the file where rsync keeps partly copied files,
/// then copies the file: rsync passes if the copy is complete and correct and
/// the partial file has gone, which shows rsync used it. None if every test
/// passed; otherwise why resuming cannot be used.
fn resume_problem(hosts: &[String]) -> Option<String> {
    let dir = std::env::temp_dir().join(format!(
        "kosmokopy_resume_test_{}_{}",
        std::process::id(),
        RUN_COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let result = resume_tests(&dir, hosts);
    let _ = fs::remove_dir_all(&dir);
    result.err()
}

fn resume_tests(dir: &Path, hosts: &[String]) -> Result<(), String> {
    let local_error = |e: std::io::Error| format!("the test could not be set up on this machine ({})", e);
    let data: Vec<u8> = (0..65_536u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let partial = &data[..16_384];
    fs::create_dir_all(dir).map_err(local_error)?;
    let probe = dir.join("probe");
    fs::write(&probe, &data).map_err(local_error)?;
    let want = compute_sha256_local(&probe).map_err(local_error)?;

    // This machine to itself.
    let out = dir.join("local");
    plant_partial(&out, partial).map_err(local_error)?;
    rsync_test(&["-a", "--checksum", PARTIAL_DIR_ARG], probe.as_os_str(), out.join("probe").as_os_str())
        .map_err(|e| format!("rsync on this machine failed a test copy with resuming on ({})", e))?;
    partial_was_used(&out, &want).map_err(|e| format!("rsync on this machine {}", e))?;

    for (n, host) in hosts.iter().enumerate() {
        let remote_dir = ssh_text(host, "mktemp -d 2>/dev/null || mktemp -d -t kosmokopy")
            .map_err(|e| format!("the test could not be set up on {} ({})", host, e))?;
        let remote_dir = remote_dir.trim().to_string();
        let result = resume_tests_with_host(host, &remote_dir, &probe, partial, &want, &dir.join(format!("from_{}", n)));
        let _ = ssh_text(host, &format!("rm -rf {}", shell_quote(&remote_dir)));
        result?;
    }
    Ok(())
}

fn resume_tests_with_host(host: &str, remote_dir: &str, probe: &Path, partial: &[u8], want: &str, back: &Path) -> Result<(), String> {
    let remote_probe = format!("{}/probe", remote_dir);
    let rsync_remote = |path: &str| -> std::ffi::OsString { remote_label(host, &rsync_escape_remote(path)).into() };
    let remote_args = ["-az", "--checksum", PARTIAL_DIR_ARG, "-e", RSYNC_SSH];

    // This machine to the host: the host keeps the partial file.
    let partial_dir = format!("{}/{}", remote_dir, PARTIAL_DIR);
    ssh_with_input(
        host,
        &format!("mkdir -p {} && cat > {}", shell_quote(&partial_dir), shell_quote(&format!("{}/probe", partial_dir))),
        partial,
    )
    .map_err(|e| format!("the test could not be set up on {} ({})", host, e))?;
    rsync_test(&remote_args, probe.as_os_str(), &rsync_remote(&remote_probe))
        .map_err(|e| format!("a test copy to {} with resuming on failed ({})", host, e))?;
    let check = ssh_text(
        host,
        &format!(
            "test ! -e {} && (sha256sum {p} 2>/dev/null || shasum -a 256 {p})",
            shell_quote(&format!("{}/probe", partial_dir)),
            p = shell_quote(&remote_probe)
        ),
    );
    if !matches!(&check, Ok(out) if out.split_whitespace().next() == Some(want)) {
        return Err(format!("rsync on {} did not reuse a partly copied file", host));
    }

    // The host to this machine: this machine keeps the partial file.
    plant_partial(back, partial).map_err(|e| format!("the test could not be set up on this machine ({})", e))?;
    rsync_test(&remote_args, &rsync_remote(&remote_probe), back.join("probe").as_os_str())
        .map_err(|e| format!("a test copy from {} with resuming on failed ({})", host, e))?;
    partial_was_used(back, want).map_err(|e| format!("rsync on this machine {} when copying from {}", e, host))
}

/// Put `partial` where rsync keeps a partly copied file called "probe" in `dir`.
fn plant_partial(dir: &Path, partial: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(dir.join(PARTIAL_DIR))?;
    fs::write(dir.join(PARTIAL_DIR).join("probe"), partial)
}

/// After a test copy into `dir`: Ok if rsync finished "probe" correctly and
/// removed the partial file it was given.
fn partial_was_used(dir: &Path, want: &str) -> Result<(), String> {
    if dir.join(PARTIAL_DIR).join("probe").exists() {
        return Err("did not reuse a partly copied file".to_string());
    }
    match compute_sha256_local(&dir.join("probe")) {
        Ok(hash) if hash == want => Ok(()),
        _ => Err("did not finish a partly copied file correctly".to_string()),
    }
}

/// Run one rsync test copy; Err holds rsync's last line of error output.
fn rsync_test(args: &[&str], from: &std::ffi::OsStr, to: &std::ffi::OsStr) -> Result<(), String> {
    match Command::new("rsync").args(args).arg(from).arg(to).output() {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            Err(match err.lines().rev().find(|l| !l.trim().is_empty()) {
                Some(line) => line.trim().to_string(),
                None => format!("exit code {}", o.status.code().unwrap_or(-1)),
            })
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Run a command on a remote host and return what it printed.
fn ssh_text(host: &str, command: &str) -> Result<String, String> {
    match Command::new("ssh").args(SSH_CTL).arg(host).arg(command).output() {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).to_string()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// Run a command on a remote host with `input` as its standard input.
fn ssh_with_input(host: &str, command: &str, input: &[u8]) -> Result<(), String> {
    let mut child = Command::new("ssh")
        .args(SSH_CTL)
        .arg(host)
        .arg(command)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input).map_err(|e| e.to_string())?;
    }
    let o = child.wait_with_output().map_err(|e| e.to_string())?;
    if o.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
    }
}

/// One end of a single-file copy: a path on this machine or on a remote host.
enum Location<'a> {
    Local(&'a Path),
    Remote { host: &'a str, path: &'a str },
}

/// Copy one file with scp (the standard method) or rsync, where at least one
/// end is on a remote host. With `resume`, rsync keeps a partly copied file.
fn copy_with(method: TransferMethod, resume: bool, from: Location, to: Location) -> Result<(), String> {
    let arg = |l: &Location| -> std::ffi::OsString {
        match l {
            Location::Local(p) => p.as_os_str().to_os_string(),
            Location::Remote { host, path } => match method {
                TransferMethod::Standard => remote_label(host, path).into(),
                TransferMethod::Rsync => remote_label(host, &rsync_escape_remote(path)).into(),
            },
        }
    };
    let (tool, status) = match method {
        TransferMethod::Standard => (
            "scp",
            Command::new("scp").args(SSH_CTL).arg("-q").arg(arg(&from)).arg(arg(&to)).status(),
        ),
        TransferMethod::Rsync => (
            "rsync",
            Command::new("rsync")
                .args(["-az", "--checksum"])
                .args(if resume { &[PARTIAL_DIR_ARG][..] } else { &[] })
                .arg("-e")
                .arg(RSYNC_SSH)
                .arg(arg(&from))
                .arg(arg(&to))
                .status(),
        ),
    };
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("{} failed (exit code {})", tool, s.code().unwrap_or(-1))),
        Err(e) => Err(format!("could not run {}: {}", tool, e)),
    }
}

/// A folder on this machine where remote to remote transfers stage each file
/// on its way through. It is removed when the run ends, however it ends.
/// When resuming, the folder is the same for every run from one source host,
/// and only its empty folders are removed, so a file partly copied from the
/// source host is still there for the next run to finish.
struct RelayDir {
    path: PathBuf,
    keep_partial_files: bool,
}

impl RelayDir {
    fn create(src_host: &str, resume: bool) -> std::io::Result<RelayDir> {
        let path = if resume {
            let host: String = src_host
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
                .collect();
            std::env::temp_dir().join("kosmokopy_relay_resume").join(host)
        } else {
            std::env::temp_dir().join(format!("kosmokopy_relay_{}", std::process::id()))
        };
        fs::create_dir_all(&path)?;
        Ok(RelayDir { path, keep_partial_files: resume })
    }
}

impl Drop for RelayDir {
    fn drop(&mut self) {
        if self.keep_partial_files {
            remove_empty_dirs(&self.path);
            // The folder that holds one per source host, if it is now empty.
            if let Some(parent) = self.path.parent() {
                let _ = fs::remove_dir(parent);
            }
        } else {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Remove every empty folder under `dir`, and `dir` itself if it ends up empty.
fn remove_empty_dirs(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                remove_empty_dirs(&entry.path());
            }
        }
    }
    let _ = fs::remove_dir(dir);
}

/// A remote source file's path relative to the source folder, and whether the
/// source was that single file (then the path is just its name).
fn remote_relative(remote_file: &str, src_base: &str) -> Option<(String, bool)> {
    if remote_file == src_base {
        return Path::new(remote_file)
            .file_name()
            .map(|n| (n.to_string_lossy().to_string(), true));
    }
    remote_file
        .strip_prefix(&format!("{}/", src_base))
        .map(|rel| (rel.to_string(), false))
}

/// An identical copy of the file is already at the destination: a copy skips
/// the file, and a move only deletes the source. The same on every route.
fn already_identical(
    ev: FileEvent,
    do_move: bool,
    delete_source: impl FnOnce() -> Result<(), String>,
    rec: &mut TransferLog,
) {
    if !do_move {
        rec.skipped(ev, "identical at destination");
        return;
    }
    match delete_source() {
        Ok(()) => rec.copied(ev.moved().note(
            "an identical copy was already at the destination, so only the source was deleted",
        )),
        Err(e) => rec.failed(ev, format!("identical at destination but failed to delete source: {}", e)),
    }
}

/// When copying to a remote host, decide where a file goes given the files
/// already there. If one is already at the planned path, the two are compared
/// (`same_content` gives the hash when they match) and the rules for a local
/// copy apply. None means the file needs no transfer (and has been recorded).
#[allow(clippy::too_many_arguments)]
fn resolve_remote_clash(
    planned: &str,
    host: &str,
    s: Settings,
    existing: &HashSet<String>,
    ev: FileEvent,
    same_content: impl FnOnce() -> Result<Option<String>, String>,
    delete_source: impl FnOnce() -> Result<(), String>,
    rec: &mut TransferLog,
) -> Option<(String, FileEvent)> {
    if !existing.contains(planned) {
        return Some((planned.to_string(), ev.to(remote_label(host, planned))));
    }
    match same_content() {
        Err(e) => {
            rec.failed(
                ev.to(remote_label(host, planned)),
                format!("could not compare with the file already at the destination: {}", e),
            );
            return None;
        }
        Ok(Some(hash)) => {
            already_identical(ev.to(remote_label(host, planned)).sha256(hash), s.do_move, delete_source, rec);
            return None;
        }
        Ok(None) => {}
    }
    match s.conflict_mode {
        ConflictMode::Skip => {
            rec.skipped(ev.to(remote_label(host, planned)), DIFFERENT_VERSION);
            None
        }
        ConflictMode::Rename => {
            let unique = find_unique_remote_path_from_set(planned, existing);
            let ev = ev.renamed_from(remote_label(host, planned)).to(remote_label(host, &unique));
            Some((unique, ev))
        }
        ConflictMode::Overwrite => Some((
            planned.to_string(),
            ev.to(remote_label(host, planned)).replaced_existing(),
        )),
    }
}

// -- File checks ----------------------------------------------------------------

/// Compare two local files byte by byte, computing the SHA-256 of their
/// content on the way. Ok(Some(hash)) when they are identical, Ok(None) when
/// they differ.
fn compare_files(a: &Path, b: &Path) -> std::io::Result<Option<String>> {
    if fs::metadata(a)?.len() != fs::metadata(b)?.len() {
        return Ok(None);
    }
    let mut fa = fs::File::open(a)?;
    let mut fb = fs::File::open(b)?;
    let mut hasher = Sha256::new();
    let mut buf_a = vec![0u8; 65_536];
    let mut buf_b = vec![0u8; 65_536];
    loop {
        let n_a = read_full(&mut fa, &mut buf_a)?;
        let n_b = read_full(&mut fb, &mut buf_b)?;
        if n_a != n_b || buf_a[..n_a] != buf_b[..n_b] {
            return Ok(None);
        }
        if n_a == 0 {
            return Ok(Some(format!("{:x}", hasher.finalize())));
        }
        hasher.update(&buf_a[..n_a]);
    }
}

/// Fill `buf` from `f`, stopping early only at the end of the file.
fn read_full(f: &mut fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let k = f.read(&mut buf[n..])?;
        if k == 0 {
            break;
        }
        n += k;
    }
    Ok(n)
}

/// SHA-256 of a local file, as lowercase hex.
fn compute_sha256_local(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 65_536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// SHA-256 of a remote file, using sha256sum or, failing that, shasum -a 256.
fn compute_sha256_remote(host: &str, remote_path: &str) -> Result<String, String> {
    let cmd = format!(
        "sha256sum {} 2>/dev/null || shasum -a 256 {} 2>/dev/null",
        shell_quote(remote_path),
        shell_quote(remote_path)
    );
    let output = Command::new("ssh")
        .args(SSH_CTL)
        .arg(host)
        .arg(&cmd)
        .output()
        .map_err(|e| format!("Failed to run SSH for hash verification: {}", e))?;

    if !output.status.success() {
        return Err(format!(
            "Remote hash command failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    // Both tools print "<hash>  <filename>".
    let stdout = String::from_utf8_lossy(&output.stdout);
    let hash = stdout
        .split_whitespace()
        .next()
        .ok_or_else(|| "Could not parse remote hash output".to_string())?;
    Ok(hash.to_lowercase())
}

/// Compare a local file with a remote one by SHA-256. Ok(Some(hash)) when they
/// match, Ok(None) when they differ.
fn verify_remote_hash(local: &Path, host: &str, remote: &str) -> Result<Option<String>, String> {
    let local_hash = compute_sha256_local(local).map_err(|e| format!("local hash error: {}", e))?;
    let remote_hash = compute_sha256_remote(host, remote)?;
    Ok(if local_hash == remote_hash { Some(local_hash) } else { None })
}

// -- Local folder to local folder (standard copy or rsync) -------------------

fn run_local_to_local_worker(
    source: &SourceSelection,
    dst: &str,
    s: Settings,
    patterns: &[String],
    cancel_flag: &AtomicBool,
    rec: &mut TransferLog,
) {
    if s.method == TransferMethod::Rsync {
        if let Err(e) = rsync_check() {
            rec.fail_run(e);
            return;
        }
    }

    let dst_path = PathBuf::from(dst);
    if !dst_path.exists() {
        if let Err(e) = fs::create_dir_all(&dst_path) {
            rec.fail_run(format!("Failed to create destination directory: {}", e));
            return;
        }
    }

    let collected = match collect_files(source, patterns) {
        Ok(c) => c,
        Err(e) => {
            rec.fail_run(e);
            return;
        }
    };
    rec.excluded(&collected.excluded_files, &collected.excluded_dirs);

    // The source folder matters only in "Folders and files" mode.
    let src_dir = match source {
        SourceSelection::Directory(d) => Some(d.as_path()),
        _ => None,
    };

    let total = collected.files.len();
    for (i, file_path) in collected.files.iter().enumerate() {
        if rec.stop_requested(cancel_flag) {
            return;
        }
        let ev = FileEvent::new(file_path.display().to_string());
        match local_destination(src_dir, s, &dst_path, file_path) {
            Ok(dest) => local_transfer_one(file_path, dest, s, ev, rec),
            Err(reason) => rec.skipped(ev, reason),
        }
        rec.progress(i + 1, total, &file_path.to_string_lossy());
    }
    rec.finish();
}

/// Where a local source file goes in a local destination folder.
fn local_destination(src_dir: Option<&Path>, s: Settings, dst_path: &Path, file_path: &Path) -> Result<PathBuf, String> {
    let dest = match (src_dir, s.transfer_mode) {
        // "Folders and files": keep the folder structure, under the source folder's name.
        (Some(sd), TransferMode::FoldersAndFiles) => match file_path.strip_prefix(sd) {
            Ok(rel) => dst_path.join(sd.file_name().unwrap_or(sd.as_os_str())).join(rel),
            Err(_) => return Err("outside source directory".to_string()),
        },
        // "Files only", or individual files: everything goes straight into the destination.
        _ => match file_path.file_name() {
            Some(name) => dst_path.join(name),
            None => return Err("no filename".to_string()),
        },
    };
    Ok(if s.strip_spaces { strip_spaces_from_path(dst_path, &dest) } else { dest })
}

/// Copy or move one file between local folders, and record what happened.
fn local_transfer_one(file_path: &Path, dest: PathBuf, s: Settings, ev: FileEvent, rec: &mut TransferLog) {
    if let Some(parent) = dest.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            rec.failed(ev.to(dest.display().to_string()), e.to_string());
            return;
        }
    }

    let mut dest = dest;
    let mut ev = ev;
    if dest.exists() {
        match compare_files(file_path, &dest) {
            Ok(Some(hash)) => {
                let ev = ev.to(dest.display().to_string()).size(file_size(file_path)).sha256(hash);
                already_identical(ev, s.do_move, || fs::remove_file(file_path).map_err(|e| e.to_string()), rec);
                return;
            }
            Ok(None) => match s.conflict_mode {
                ConflictMode::Skip => {
                    rec.skipped(ev.to(dest.display().to_string()), DIFFERENT_VERSION);
                    return;
                }
                ConflictMode::Rename => {
                    let unique = find_unique_local_path(&dest);
                    ev = ev.renamed_from(dest.display().to_string());
                    dest = unique;
                }
                ConflictMode::Overwrite => ev = ev.replaced_existing(),
            },
            Err(e) => {
                rec.failed(ev.to(dest.display().to_string()), format!("could not compare with destination: {}", e));
                return;
            }
        }
    }
    let ev = ev.to(dest.display().to_string());

    // A move within one file system just renames the file: no copy is made,
    // so there is no copy to check.
    if s.do_move && fs::rename(file_path, &dest).is_ok() {
        let ev = ev.size(file_size(&dest));
        let ev = match compute_sha256_local(&dest) {
            Ok(hash) => ev.sha256(hash),
            Err(_) => ev,
        };
        rec.copied(ev.moved());
        return;
    }

    let copy_result = match s.method {
        TransferMethod::Standard => fs::copy(file_path, &dest).map(|_| ()).map_err(|e| e.to_string()),
        TransferMethod::Rsync => match Command::new("rsync")
            .args(["-a", "--checksum"])
            .args(if s.resume { &[PARTIAL_DIR_ARG][..] } else { &[] })
            .arg(file_path)
            .arg(&dest)
            .status()
        {
            Ok(st) if st.success() => Ok(()),
            Ok(st) => Err(format!("rsync failed (exit code {})", st.code().unwrap_or(-1))),
            Err(e) => Err(e.to_string()),
        },
    };
    if let Err(e) = copy_result {
        rec.failed(ev, e);
        return;
    }

    // Check the copy byte by byte before reporting it (or deleting the source).
    match compare_files(file_path, &dest) {
        Ok(Some(hash)) => {
            let ev = ev.size(file_size(&dest)).sha256(hash);
            if !s.do_move {
                rec.copied(ev);
                return;
            }
            match fs::remove_file(file_path) {
                Ok(()) => rec.copied(ev.moved()),
                Err(e) => rec.copied_but_source_kept(ev, format!("transferred and verified but failed to delete source: {}", e)),
            }
        }
        Ok(None) => {
            let _ = fs::remove_file(&dest);
            rec.failed(ev, if s.do_move {
                "integrity check failed: byte comparison mismatch (original retained, copy removed)"
            } else {
                "integrity check failed: byte comparison mismatch (copy removed)"
            });
        }
        Err(e) => rec.failed(ev, if s.do_move {
            format!("transferred but verification failed: {} (original retained)", e)
        } else {
            format!("transferred but could not verify: {}", e)
        }),
    }
}

// -- Local files to a remote host (scp or rsync) ------------------------------

fn run_local_to_remote_worker(
    source: &SourceSelection,
    host: &str,
    remote_base: &str,
    s: Settings,
    patterns: &[String],
    cancel_flag: &AtomicBool,
    rec: &mut TransferLog,
) {
    if let Err(e) = ssh_check(host) {
        rec.fail_run(e);
        return;
    }
    if s.method == TransferMethod::Rsync {
        if let Err(e) = rsync_check() {
            rec.fail_run(e);
            return;
        }
    }

    let collected = match collect_files(source, patterns) {
        Ok(c) => c,
        Err(e) => {
            rec.fail_run(e);
            return;
        }
    };
    rec.excluded(&collected.excluded_files, &collected.excluded_dirs);
    if collected.files.is_empty() {
        rec.finish();
        return;
    }

    let src_dir = match source {
        SourceSelection::Directory(d) => Some(d.as_path()),
        _ => None,
    };

    // Work out every file's remote path first, so all folders can be made in one call.
    let remote_base = remote_base.trim_end_matches('/');
    let mut transfers: Vec<(&PathBuf, String)> = Vec::new();
    let mut remote_dirs: HashSet<String> = HashSet::new();
    remote_dirs.insert(remote_base.to_string());

    for file_path in &collected.files {
        let rel = match (src_dir, s.transfer_mode) {
            (Some(sd), TransferMode::FoldersAndFiles) => match file_path.strip_prefix(sd) {
                Ok(rel) => {
                    let root = sd.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                    if root.is_empty() {
                        rel.to_string_lossy().to_string()
                    } else {
                        format!("{}/{}", root, rel.to_string_lossy())
                    }
                }
                Err(_) => {
                    rec.skipped(FileEvent::new(file_path.display().to_string()), "outside source directory");
                    continue;
                }
            },
            _ => match file_path.file_name() {
                Some(f) => f.to_string_lossy().to_string(),
                None => {
                    rec.skipped(FileEvent::new(file_path.display().to_string()), "no filename");
                    continue;
                }
            },
        };
        // Spaces go from what is copied, never from the destination folder typed in.
        let rel = if s.strip_spaces { rel.replace(' ', "") } else { rel };
        let remote_file = format!("{}/{}", remote_base, rel);
        if let Some(parent) = Path::new(&remote_file).parent() {
            remote_dirs.insert(parent.to_string_lossy().to_string());
        }
        transfers.push((file_path, remote_file));
    }

    if let Err(e) = remote_mkdirs(host, &remote_dirs) {
        rec.fail_run(format!("Failed to create remote directories: {}", e));
        return;
    }

    let mut existing = remote_existing_files(host, remote_base);
    let total = transfers.len();
    for (i, (local, planned)) in transfers.iter().enumerate() {
        if rec.stop_requested(cancel_flag) {
            return;
        }
        upload_one(local, planned, host, s, &mut existing, rec);
        rec.progress(i + 1, total, &local.to_string_lossy());
    }
    rec.finish();
}

/// Send one local file to a remote host, check it, and record what happened.
fn upload_one(local: &Path, planned: &str, host: &str, s: Settings, existing: &mut HashSet<String>, rec: &mut TransferLog) {
    let ev = FileEvent::new(local.display().to_string()).size(file_size(local));
    let (remote, ev) = match resolve_remote_clash(
        planned,
        host,
        s,
        existing,
        ev,
        || verify_remote_hash(local, host, planned),
        || fs::remove_file(local).map_err(|e| e.to_string()),
        rec,
    ) {
        Some(x) => x,
        None => return,
    };

    if let Err(e) = copy_with(s.method, s.resume, Location::Local(local), Location::Remote { host, path: &remote }) {
        rec.failed(ev, e);
        return;
    }
    // The file is now there, so a later file in this run with the same path is a clash.
    existing.insert(remote.clone());

    match verify_remote_hash(local, host, &remote) {
        Ok(Some(hash)) => {
            let ev = ev.sha256(hash);
            if !s.do_move {
                rec.copied(ev);
                return;
            }
            match fs::remove_file(local) {
                Ok(()) => rec.copied(ev.moved()),
                Err(e) => rec.copied_but_source_kept(ev, format!("transferred and verified but failed to delete local: {}", e)),
            }
        }
        Ok(None) => {
            // Hash mismatch: remove the bad remote copy and keep the source.
            ssh_rm(host, &remote);
            existing.remove(&remote);
            rec.failed(ev, "integrity check failed: hash mismatch (original retained, remote copy removed)");
        }
        Err(e) => rec.failed(ev, if s.do_move {
            format!("transferred but verification failed: {} (original retained)", e)
        } else {
            format!("transferred but could not verify: {}", e)
        }),
    }
}

// -- Remote host to a local folder (scp or rsync) ----------------------------

fn run_remote_to_local_worker(
    src_host: &str,
    src_remote_base: &str,
    local_dst: &str,
    s: Settings,
    patterns: &[String],
    cancel_flag: &AtomicBool,
    rec: &mut TransferLog,
) {
    if let Err(e) = ssh_check(src_host) {
        rec.fail_run(e);
        return;
    }
    if s.method == TransferMethod::Rsync {
        if let Err(e) = rsync_check() {
            rec.fail_run(e);
            return;
        }
    }

    let collected = match collect_remote_files(src_host, src_remote_base, patterns) {
        Ok(c) => c,
        Err(e) => {
            rec.fail_run(e);
            return;
        }
    };
    rec.excluded(
        &remote_labels(src_host, &collected.excluded_files),
        &remote_labels(src_host, &collected.excluded_dirs),
    );
    if collected.files.is_empty() {
        rec.finish();
        return;
    }

    let dst_path = PathBuf::from(local_dst);
    if !dst_path.exists() {
        if let Err(e) = fs::create_dir_all(&dst_path) {
            rec.fail_run(format!("Failed to create destination directory: {}", e));
            return;
        }
    }

    let src_base = src_remote_base.trim_end_matches('/');
    let src_root_name = Path::new(src_base)
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();

    let total = collected.files.len();
    for (i, remote_file) in collected.files.iter().enumerate() {
        if rec.stop_requested(cancel_flag) {
            return;
        }
        let ev = FileEvent::new(remote_label(src_host, remote_file));
        match remote_relative(remote_file, src_base) {
            Some((rel, is_single_file)) => {
                let dest = match s.transfer_mode {
                    // A single file goes straight into the destination, like a single local file.
                    TransferMode::FoldersAndFiles => {
                        if src_root_name.is_empty() || is_single_file {
                            dst_path.join(&rel)
                        } else {
                            dst_path.join(&src_root_name).join(&rel)
                        }
                    }
                    TransferMode::FilesOnly => match Path::new(&rel).file_name() {
                        Some(name) => dst_path.join(name),
                        None => dst_path.join(&rel),
                    },
                };
                let dest = if s.strip_spaces { strip_spaces_from_path(&dst_path, &dest) } else { dest };
                download_one(src_host, remote_file, dest, s, ev, rec);
            }
            None => rec.skipped(ev, "outside source directory"),
        }
        rec.progress(i + 1, total, remote_file);
    }
    rec.finish();
}

/// Fetch one remote file into a local folder, check it, and record what happened.
fn download_one(src_host: &str, remote_file: &str, dest: PathBuf, s: Settings, ev: FileEvent, rec: &mut TransferLog) {
    if let Some(parent) = dest.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            rec.failed(ev.to(dest.display().to_string()), e.to_string());
            return;
        }
    }

    let mut dest = dest;
    let mut ev = ev;
    if dest.exists() {
        // Compare with the file already there, as for a local copy.
        match verify_remote_hash(&dest, src_host, remote_file) {
            Err(e) => {
                rec.failed(
                    ev.to(dest.display().to_string()),
                    format!("could not compare with the file already at the destination: {}", e),
                );
                return;
            }
            Ok(Some(hash)) => {
                let ev = ev.to(dest.display().to_string()).size(file_size(&dest)).sha256(hash);
                already_identical(ev, s.do_move, || delete_remote_source(src_host, remote_file), rec);
                return;
            }
            Ok(None) => {}
        }
        match s.conflict_mode {
            ConflictMode::Skip => {
                rec.skipped(ev.to(dest.display().to_string()), DIFFERENT_VERSION);
                return;
            }
            ConflictMode::Rename => {
                let unique = find_unique_local_path(&dest);
                ev = ev.renamed_from(dest.display().to_string());
                dest = unique;
            }
            ConflictMode::Overwrite => ev = ev.replaced_existing(),
        }
    }
    let ev = ev.to(dest.display().to_string());

    if let Err(e) = copy_with(s.method, s.resume, Location::Remote { host: src_host, path: remote_file }, Location::Local(&dest)) {
        rec.failed(ev, format!("download from source failed: {}", e));
        return;
    }

    match verify_remote_hash(&dest, src_host, remote_file) {
        Ok(Some(hash)) => {
            let ev = ev.size(file_size(&dest)).sha256(hash);
            if !s.do_move {
                rec.copied(ev);
            } else if ssh_rm(src_host, remote_file) {
                rec.copied(ev.moved());
            } else {
                rec.copied_but_source_kept(ev, "downloaded and verified but failed to delete from source");
            }
        }
        Ok(None) => {
            let _ = fs::remove_file(&dest);
            rec.failed(ev, "download integrity check failed: hash mismatch (local copy removed)");
        }
        Err(e) => rec.failed(ev, if s.do_move {
            format!("downloaded but verification failed: {} (source retained)", e)
        } else {
            format!("downloaded but could not verify: {}", e)
        }),
    }
}

// -- Remote host to remote host, through this machine (scp or rsync) --------

#[allow(clippy::too_many_arguments)]
fn run_remote_to_remote_worker(
    src_host: &str,
    src_remote_base: &str,
    dst_host: &str,
    dst_remote_base: &str,
    s: Settings,
    patterns: &[String],
    cancel_flag: &AtomicBool,
    rec: &mut TransferLog,
) {
    for host in [src_host, dst_host] {
        if let Err(e) = ssh_check(host) {
            rec.fail_run(e);
            return;
        }
    }
    if s.method == TransferMethod::Rsync {
        if let Err(e) = rsync_check() {
            rec.fail_run(e);
            return;
        }
    }

    let collected = match collect_remote_files(src_host, src_remote_base, patterns) {
        Ok(c) => c,
        Err(e) => {
            rec.fail_run(e);
            return;
        }
    };
    rec.excluded(
        &remote_labels(src_host, &collected.excluded_files),
        &remote_labels(src_host, &collected.excluded_dirs),
    );
    if collected.files.is_empty() {
        rec.finish();
        return;
    }

    let relay = match RelayDir::create(src_host, s.resume) {
        Ok(d) => d,
        Err(e) => {
            rec.fail_run(format!("Failed to create temp directory: {}", e));
            return;
        }
    };

    let src_base = src_remote_base.trim_end_matches('/');
    let src_root_name = Path::new(src_base)
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();
    let dst_base = dst_remote_base.trim_end_matches('/');

    // Work out every file's destination first, so all folders can be made in one call.
    let mut transfers: Vec<(&String, String, PathBuf)> = Vec::new(); // (source, destination, staging copy)
    let mut dst_dirs: HashSet<String> = HashSet::new();
    dst_dirs.insert(dst_base.to_string());

    for remote_file in &collected.files {
        let (rel, is_single_file) = match remote_relative(remote_file, src_base) {
            Some(x) => x,
            None => {
                rec.skipped(FileEvent::new(remote_label(src_host, remote_file)), "outside source directory");
                continue;
            }
        };
        let dst_rel = match s.transfer_mode {
            TransferMode::FoldersAndFiles => {
                if src_root_name.is_empty() || is_single_file {
                    rel.clone()
                } else {
                    format!("{}/{}", src_root_name, rel)
                }
            }
            TransferMode::FilesOnly => Path::new(&rel)
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| rel.clone()),
        };
        // Spaces go from what is copied, never from the destination folder typed in.
        let dst_rel = if s.strip_spaces { dst_rel.replace(' ', "") } else { dst_rel };
        let dst_remote = format!("{}/{}", dst_base, dst_rel);
        if let Some(parent) = Path::new(&dst_remote).parent() {
            dst_dirs.insert(parent.to_string_lossy().to_string());
        }
        transfers.push((remote_file, dst_remote, relay.path.join(&rel)));
    }

    if let Err(e) = remote_mkdirs(dst_host, &dst_dirs) {
        rec.fail_run(format!("Failed to create remote directories on destination: {}", e));
        return;
    }

    let mut existing = remote_existing_files(dst_host, dst_base);
    let total = transfers.len();
    for (i, (src_remote, planned, staging)) in transfers.iter().enumerate() {
        if rec.stop_requested(cancel_flag) {
            return;
        }
        relay_one(src_host, src_remote, dst_host, planned, staging, s, &mut existing, rec);
        rec.progress(i + 1, total, src_remote);
    }
    rec.finish();
}

/// Bring one file from the source host to this machine, check it, send it to
/// the destination host, check it again, and record what happened.
#[allow(clippy::too_many_arguments)]
fn relay_one(
    src_host: &str,
    src_remote: &str,
    dst_host: &str,
    planned: &str,
    staging: &Path,
    s: Settings,
    existing: &mut HashSet<String>,
    rec: &mut TransferLog,
) {
    let ev = FileEvent::new(remote_label(src_host, src_remote));
    let (dst_remote, ev) = match resolve_remote_clash(
        planned,
        dst_host,
        s,
        existing,
        ev,
        || {
            let source = compute_sha256_remote(src_host, src_remote)?;
            let there = compute_sha256_remote(dst_host, planned)?;
            Ok(if source == there { Some(source) } else { None })
        },
        || delete_remote_source(src_host, src_remote),
        rec,
    ) {
        Some(x) => x,
        None => return,
    };

    if let Some(parent) = staging.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            rec.failed(ev, format!("temp dir error: {}", e));
            return;
        }
    }

    // 1. Source host to this machine.
    if let Err(e) = copy_with(s.method, s.resume, Location::Remote { host: src_host, path: src_remote }, Location::Local(staging)) {
        rec.failed(ev, format!("download from source failed: {}", e));
        return;
    }
    match verify_remote_hash(staging, src_host, src_remote) {
        Ok(Some(_)) => {}
        Ok(None) => {
            let _ = fs::remove_file(staging);
            rec.failed(ev, "download integrity check failed: hash mismatch");
            return;
        }
        Err(e) => {
            let _ = fs::remove_file(staging);
            rec.failed(ev, format!("download verification error: {}", e));
            return;
        }
    }
    let ev = ev.size(file_size(staging));

    // 2. This machine to the destination host.
    if let Err(e) = copy_with(s.method, s.resume, Location::Local(staging), Location::Remote { host: dst_host, path: &dst_remote }) {
        let _ = fs::remove_file(staging);
        rec.failed(ev, format!("upload to destination failed: {}", e));
        return;
    }
    // The file is now there, so a later file in this run with the same path is a clash.
    existing.insert(dst_remote.clone());

    let check = verify_remote_hash(staging, dst_host, &dst_remote);
    let _ = fs::remove_file(staging);
    match check {
        Ok(Some(hash)) => {
            let ev = ev.sha256(hash);
            if !s.do_move {
                rec.copied(ev);
            } else if ssh_rm(src_host, src_remote) {
                rec.copied(ev.moved());
            } else {
                rec.copied_but_source_kept(ev, "transferred and verified but failed to delete from source");
            }
        }
        Ok(None) => {
            // Hash mismatch: remove the bad copy and keep the source.
            ssh_rm(dst_host, &dst_remote);
            existing.remove(&dst_remote);
            rec.failed(ev, "upload integrity check failed: hash mismatch (source retained, dest copy removed)");
        }
        Err(e) => rec.failed(ev, if s.do_move {
            format!("uploaded but verification failed: {} (source retained)", e)
        } else {
            format!("uploaded but could not verify: {}", e)
        }),
    }
}

// -- Unit tests -----------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_folder(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kosmokopy_unit_{}_{}_{}",
            label,
            std::process::id(),
            RUN_COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn job() -> TransferJob {
        TransferJob {
            source: SourceSelection::Directory(PathBuf::from("/src/photos")),
            destination: "host:/dst".to_string(),
            settings: Settings {
                do_move: false,
                conflict_mode: ConflictMode::Rename,
                strip_spaces: false,
                transfer_mode: TransferMode::FilesOnly,
                method: TransferMethod::Rsync,
                resume: false,
            },
            patterns: vec!["/cache".to_string(), "~*.tmp".to_string()],
        }
    }

    fn read_lines(path: &str) -> Vec<String> {
        fs::read_to_string(path).unwrap().lines().map(|l| l.to_string()).collect()
    }

    #[test]
    fn json_strings_are_escaped() {
        let mut out = String::new();
        push_json_string(&mut out, "a\"b\\c\nd\te\u{1}f\u{e9}");
        assert_eq!(out, "\"a\\\"b\\\\c\\nd\\te\\u0001f\u{e9}\"");
    }

    #[test]
    fn json_line_builds_one_object() {
        let mut l = JsonLine::new();
        l.text("a", "x").number("n", 3).flag("f", false).list("l", &["p".to_string(), "q".to_string()]).text_or_null("z", None);
        assert_eq!(l.finish(), "{\"a\":\"x\",\"n\":3,\"f\":false,\"l\":[\"p\",\"q\"],\"z\":null}");
    }

    #[test]
    fn dates_are_converted_correctly() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        // 2000-02-29 and 2024-02-29 are leap days; 2100 is not a leap year.
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(47_540), (2100, 2, 28));
        assert_eq!(civil_from_days(47_541), (2100, 3, 1));
    }

    #[test]
    fn times_are_formatted_in_utc() {
        let t = UNIX_EPOCH + std::time::Duration::from_millis(1_797_237_203_472);
        assert_eq!(iso_utc(t), "2026-12-14T08:33:23.472Z");
        assert_eq!(file_stamp(t), "2026-12-14_083323Z");
    }

    #[test]
    fn unique_remote_names_skip_names_in_use() {
        let mut existing: HashSet<String> = HashSet::new();
        existing.insert("/d/same.txt".to_string());
        assert_eq!(find_unique_remote_path_from_set("/d/same.txt", &existing), "/d/same_1.txt");
        existing.insert("/d/same_1.txt".to_string());
        assert_eq!(find_unique_remote_path_from_set("/d/same.txt", &existing), "/d/same_2.txt");
    }

    fn settings(conflict_mode: ConflictMode, do_move: bool) -> Settings {
        Settings { conflict_mode, do_move, ..job().settings }
    }

    #[test]
    fn remote_clash_sees_files_written_earlier_in_the_run() {
        let dir = temp_folder("clash");
        let (tx, _rx) = mpsc::channel();
        let mut rec = TransferLog::start(&dir, &job(), "test", tx).unwrap();
        let mut existing: HashSet<String> = HashSet::new();
        let differ = || Ok(None);
        let keep = || -> Result<(), String> { panic!("the source must not be deleted") };
        let rename = settings(ConflictMode::Rename, false);

        // The first file takes the name; once written it is in the set.
        let (first, _) = resolve_remote_clash("/d/same.txt", "h", rename, &existing, FileEvent::new("a".into()), differ, keep, &mut rec).unwrap();
        assert_eq!(first, "/d/same.txt");
        existing.insert(first);

        // A second, different file with that name is renamed, skipped or overwritten.
        let (second, ev) = resolve_remote_clash("/d/same.txt", "h", rename, &existing, FileEvent::new("b".into()), differ, keep, &mut rec).unwrap();
        assert_eq!(second, "/d/same_1.txt");
        assert_eq!(ev.renamed_from.as_deref(), Some("h:/d/same.txt"));
        let skip = settings(ConflictMode::Skip, false);
        assert!(resolve_remote_clash("/d/same.txt", "h", skip, &existing, FileEvent::new("c".into()), differ, keep, &mut rec).is_none());
        let overwrite = settings(ConflictMode::Overwrite, false);
        let (_, ev) = resolve_remote_clash("/d/same.txt", "h", overwrite, &existing, FileEvent::new("d".into()), differ, keep, &mut rec).unwrap();
        assert!(ev.replaced_existing);
        assert_eq!(rec.skipped, vec!["c: different version exists at destination".to_string()]);
        rec.finish();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_clash_with_an_identical_file_follows_the_local_rules() {
        let dir = temp_folder("identical");
        let (tx, _rx) = mpsc::channel();
        let mut rec = TransferLog::start(&dir, &job(), "test", tx).unwrap();
        let existing: HashSet<String> = ["/d/same.txt".to_string()].into_iter().collect();
        let same = || Ok(Some("abc".to_string()));
        let keep = || -> Result<(), String> { panic!("a copy must not delete the source") };

        // Whatever the setting, a copy skips a file that is already there unchanged.
        for mode in [ConflictMode::Skip, ConflictMode::Overwrite, ConflictMode::Rename] {
            assert!(resolve_remote_clash("/d/same.txt", "h", settings(mode, false), &existing, FileEvent::new("a".into()), same, keep, &mut rec).is_none());
        }
        assert_eq!(rec.skipped.len(), 3);
        assert!(rec.skipped.iter().all(|s| s == "a: identical at destination"));

        // A move deletes only the source.
        let deleted = Cell::new(false);
        let move_it = settings(ConflictMode::Overwrite, true);
        let delete = || {
            deleted.set(true);
            Ok(())
        };
        assert!(resolve_remote_clash("/d/same.txt", "h", move_it, &existing, FileEvent::new("b".into()), same, delete, &mut rec).is_none());
        assert!(deleted.get());
        assert_eq!(rec.copied, 1);

        // If the files cannot be compared, the file fails rather than being guessed at.
        let cannot = || Err("no connection".to_string());
        assert!(resolve_remote_clash("/d/same.txt", "h", move_it, &existing, FileEvent::new("c".into()), cannot, keep, &mut rec).is_none());
        assert_eq!(rec.errors, vec!["c: could not compare with the file already at the destination: no connection".to_string()]);
        rec.finish();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn note_on_sources_kept_after_a_move() {
        let skipped = vec![
            "/src/a.jpg: different version exists at destination".to_string(),
            "/src/b.jpg: identical at destination".to_string(),
            "host:/src/c.jpg: different version exists at destination".to_string(),
        ];
        let note = kept_sources_note(true, &skipped).unwrap();
        assert!(note.starts_with("2 file(s) were not moved"), "{}", note);
        assert!(note.contains("Overwrite or Auto-rename"));
        // A copy keeps every source anyway, and a move with nothing kept needs no note.
        assert!(kept_sources_note(false, &skipped).is_none());
        assert!(kept_sources_note(true, &skipped[1..2]).is_none());
    }

    #[test]
    fn exclusions_match_by_kind() {
        let ex = Exclusions::parse(&[
            "/cache".to_string(),
            "skip.log".to_string(),
            "~/build*".to_string(),
            "~*.TMP".to_string(),
        ]);
        assert!(ex.dir_excluded("cache"));
        assert!(!ex.file_excluded("cache"));
        assert!(ex.file_excluded("skip.log"));
        assert!(ex.dir_excluded("build_out"));
        assert!(ex.file_excluded("data.tmp"));
        assert!(!ex.dir_excluded("data.tmp"));
    }

    #[test]
    fn compare_files_returns_the_hash_only_when_identical() {
        let dir = temp_folder("compare");
        let (a, b, c) = (dir.join("a"), dir.join("b"), dir.join("c"));
        fs::write(&a, vec![7u8; 200_000]).unwrap();
        fs::write(&b, vec![7u8; 200_000]).unwrap();
        let mut different = vec![7u8; 200_000];
        different[150_000] = 8;
        fs::write(&c, different).unwrap();
        assert_eq!(compare_files(&a, &b).unwrap(), Some(compute_sha256_local(&a).unwrap()));
        assert_eq!(compare_files(&a, &c).unwrap(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_counts_and_records_every_outcome() {
        let dir = temp_folder("log");
        let (tx, rx) = mpsc::channel();
        let mut rec = TransferLog::start(&dir, &job(), "test", tx).unwrap();
        rec.excluded(&["/src/photos/a.tmp".to_string()], &["/src/photos/cache".to_string()]);
        rec.copied(FileEvent::new("/src/photos/1.jpg".into()).to("host:/dst/1.jpg".into()).size(Some(5)).sha256("ab".into()));
        rec.copied(FileEvent::new("/src/photos/2.jpg".into()).to("host:/dst/2.jpg".into()).moved());
        rec.copied_but_source_kept(FileEvent::new("/src/photos/3.jpg".into()), "failed to delete source");
        rec.skipped(FileEvent::new("/src/photos/4.jpg".into()), "already exists at destination");
        rec.failed(FileEvent::new("/src/photos/5.jpg".into()), "scp failed (exit code 1)");
        rec.finish();
        let path = rec.log_path().unwrap();

        match rx.try_recv().unwrap() {
            WorkerMsg::Finished(s) => {
                assert_eq!(s.copied, 3);
                assert_eq!(s.skipped, vec!["/src/photos/4.jpg: already exists at destination".to_string()]);
                assert_eq!(s.errors.len(), 2);
                assert_eq!((s.excluded_files, s.excluded_dirs), (1, 1));
                assert_eq!(s.log.as_deref(), Some(path.as_str()));
            }
            _ => panic!("expected Finished"),
        }

        let lines = read_lines(&path);
        assert_eq!(lines.len(), 9);
        assert!(lines[0].contains("\"event\":\"run_started\""));
        assert!(lines[0].contains("\"if_file_exists\":\"rename\""));
        assert!(lines[0].contains("\"exclusions\":[\"/cache\",\"~*.tmp\"]"));
        assert!(lines[1].contains("\"kind\":\"folder\""));
        assert!(lines[2].contains("\"kind\":\"file\""));
        assert!(lines[3].contains("\"outcome\":\"copied\"") && lines[3].contains("\"size\":5") && lines[3].contains("\"sha256\":\"ab\""));
        assert!(lines[4].contains("\"outcome\":\"moved\""));
        assert!(lines[5].contains("\"outcome\":\"copied\"") && lines[5].contains("\"reason\":\"failed to delete source\""));
        assert!(lines[6].contains("\"outcome\":\"skipped\""));
        assert!(lines[7].contains("\"outcome\":\"failed\""));
        assert!(lines[8].contains("\"status\":\"finished\"") && lines[8].contains("\"copied\":3") && lines[8].contains("\"errors\":2"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_abandoned_run_still_gets_a_last_line() {
        let dir = temp_folder("abandoned");
        let (tx, _rx) = mpsc::channel();
        let rec = TransferLog::start(&dir, &job(), "test", tx).unwrap();
        let path = rec.log_path().unwrap();
        drop(rec);
        let lines = read_lines(&path);
        assert_eq!(lines.len(), 2);
        assert!(lines[1].contains("\"status\":\"interrupted\""));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelling_is_recorded() {
        let dir = temp_folder("cancel");
        let (tx, rx) = mpsc::channel();
        let mut rec = TransferLog::start(&dir, &job(), "test", tx).unwrap();
        let flag = AtomicBool::new(false);
        assert!(!rec.stop_requested(&flag));
        flag.store(true, Ordering::SeqCst);
        assert!(rec.stop_requested(&flag));
        assert!(matches!(rx.try_recv().unwrap(), WorkerMsg::Cancelled(_)));
        let lines = read_lines(&rec.log_path().unwrap());
        assert!(lines.last().unwrap().contains("\"status\":\"cancelled\""));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_log_folder_that_cannot_be_made_is_an_error() {
        let dir = temp_folder("blocked");
        let blocker = dir.join("not_a_folder");
        fs::write(&blocker, b"x").unwrap();
        let (tx, _rx) = mpsc::channel();
        assert!(TransferLog::start(&blocker.join("logs"), &job(), "test", tx).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
