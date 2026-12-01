use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ffi::OsString,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, Sender, TryRecvError, channel},
    },
    time::Instant,
};

use anyhow::Result;
use floem::{
    ext_event::{create_ext_action, create_signal_from_channel},
    keyboard::Modifiers,
    reactive::{
        ReadSignal, RwSignal, Scope, SignalGet, SignalUpdate, SignalWith,
        use_context,
    },
};
use im::Vector;
use itertools::Itertools;
use lapce_core::{
    buffer::rope_text::RopeText, command::FocusCommand, language::LapceLanguage,
    line_ending::LineEnding, mode::Mode, movement::Movement, selection::Selection,
    syntax::Syntax,
};
use lapce_rpc::proxy::{PathRequest, ProxyResponse};
use lapce_xi_rope::Rope;
use lsp_types::{DocumentSymbol, DocumentSymbolResponse};
use nucleo::Utf32Str;
use strum::{EnumMessage, IntoEnumIterator};
use tracing::error;

use self::{
    item::{PaletteItem, PaletteItemContent},
    kind::PaletteKind,
};
use crate::{
    command::{
        CommandExecuted, CommandKind, InternalCommand, LapceCommand, WindowCommand,
    },
    db::LapceDb,
    debug::{RunDebugConfigs, RunDebugMode},
    editor::{
        EditorData,
        location::{EditorLocation, EditorPosition},
    },
    keypress::{KeyPressData, KeyPressFocus, condition::Condition},
    lsp::path_from_url,
    main_split::MainSplitData,
    source_control::SourceControlData,
    window_tab::{CommonData, Focus},
    workspace::{LapceWorkspace, LapceWorkspaceType, SshHost},
};

pub mod item;
pub mod kind;

pub const DEFAULT_RUN_TOML: &str = include_str!("../../defaults/run.toml");

#[derive(Clone, PartialEq, Eq)]
pub enum PaletteStatus {
    Inactive,
    Started,
    Done,
}

#[derive(Clone, Debug)]
pub struct PaletteInput {
    pub input: String,
    pub kind: PaletteKind,
}

impl PaletteInput {
    /// Update the current input in the palette, and the kind of palette it is
    pub fn update_input(&mut self, input: String, kind: PaletteKind) {
        self.kind = kind.get_palette_kind(&input);
        self.input = self.kind.get_input(&input).to_string();
    }
}

#[derive(Clone)]
pub struct PaletteData {
    run_id_counter: Arc<AtomicU64>,
    pub run_id: RwSignal<u64>,
    pub workspace: Arc<LapceWorkspace>,
    pub status: RwSignal<PaletteStatus>,
    pub index: RwSignal<usize>,
    pub preselect_index: RwSignal<Option<usize>>,
    pub items: RwSignal<im::Vector<PaletteItem>>,
    pub filtered_items: ReadSignal<im::Vector<PaletteItem>>,
    pub input: RwSignal<PaletteInput>,
    kind: RwSignal<PaletteKind>,
    pub input_editor: EditorData,
    pub preview_editor: EditorData,
    pub has_preview: RwSignal<bool>,
    pub keypress: ReadSignal<KeyPressData>,
    /// Listened on for which entry in the palette has been clicked
    pub clicked_index: RwSignal<Option<usize>>,
    pub executed_commands: Rc<RefCell<HashMap<String, Instant>>>,
    pub executed_run_configs: Rc<RefCell<HashMap<(RunDebugMode, String), Instant>>>,
    pub main_split: MainSplitData,
    pub references: RwSignal<Vec<EditorLocation>>,
    /// Candidate class names for "Import PHP Class".
    pub import_candidates: RwSignal<Vec<String>>,
    pub source_control: SourceControlData,
    pub common: Rc<CommonData>,
    left_diff_path: RwSignal<Option<PathBuf>>,
    file_chooser_directory: RwSignal<Option<PathBuf>>,
}

impl std::fmt::Debug for PaletteData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaletteData").finish()
    }
}

impl PaletteData {
    pub fn new(
        cx: Scope,
        workspace: Arc<LapceWorkspace>,
        main_split: MainSplitData,
        keypress: ReadSignal<KeyPressData>,
        source_control: SourceControlData,
        common: Rc<CommonData>,
    ) -> Self {
        let status = cx.create_rw_signal(PaletteStatus::Inactive);
        let items = cx.create_rw_signal(im::Vector::new());
        let preselect_index = cx.create_rw_signal(None);
        let index = cx.create_rw_signal(0);
        let references = cx.create_rw_signal(Vec::new());
        let import_candidates = cx.create_rw_signal(Vec::new());
        let input = cx.create_rw_signal(PaletteInput {
            input: "".to_string(),
            kind: PaletteKind::File,
        });
        let kind = cx.create_rw_signal(PaletteKind::File);
        let input_editor = main_split.editors.make_local(cx, common.clone());
        let preview_editor = main_split.editors.make_local(cx, common.clone());
        let has_preview = cx.create_rw_signal(false);
        let run_id = cx.create_rw_signal(0);
        let run_id_counter = Arc::new(AtomicU64::new(0));

        let (run_tx, run_rx) = channel();
        {
            let run_id = run_id.read_only();
            let input = input.read_only();
            let items = items.read_only();
            let tx = run_tx;
            {
                let tx = tx.clone();
                // this effect only monitors items change
                cx.create_effect(move |_| {
                    let items = items.get();
                    let input = input.get_untracked();
                    let run_id = run_id.get_untracked();
                    let preselect_index =
                        preselect_index.try_update(|i| i.take()).unwrap();
                    let items = if input.kind == PaletteKind::SCMReferences {
                        Self::with_create_branch_item(&input.input, &items)
                    } else {
                        items
                    };
                    if let Err(err) =
                        tx.send((run_id, input.input, items, preselect_index))
                    {
                        tracing::error!("{:?}", err);
                    }
                });
            }
            // this effect only monitors input change
            cx.create_effect(move |last_kind| {
                let input = input.get();
                let kind = input.kind;
                if last_kind != Some(kind) {
                    return kind;
                }
                let items = items.get_untracked();
                let run_id = run_id.get_untracked();
                let items = if kind == PaletteKind::SCMReferences {
                    Self::with_create_branch_item(&input.input, &items)
                } else {
                    items
                };
                if let Err(err) = tx.send((run_id, input.input, items, None)) {
                    tracing::error!("{:?}", err);
                }
                kind
            });
        }
        let (resp_tx, resp_rx) = channel();
        {
            let run_id = run_id_counter.clone();
            std::thread::Builder::new()
                .name("PaletteUpdateProcess".to_owned())
                .spawn(move || {
                    Self::update_process(run_id, run_rx, resp_tx);
                })
                .unwrap();
        }
        let (filtered_items, set_filtered_items) =
            cx.create_signal(im::Vector::new());
        {
            let resp = create_signal_from_channel(resp_rx);
            let run_id = run_id.read_only();
            let input = input.read_only();
            cx.create_effect(move |_| {
                if let Some((
                    filter_run_id,
                    filter_input,
                    new_items,
                    preselect_index,
                )) = resp.get()
                {
                    if run_id.get_untracked() == filter_run_id
                        && input.get_untracked().input == filter_input
                    {
                        set_filtered_items.set(new_items);
                        let i = preselect_index.unwrap_or(0);
                        index.set(i);
                    }
                }
            });
        }

        let clicked_index = cx.create_rw_signal(Option::<usize>::None);
        let left_diff_path = cx.create_rw_signal(None);
        let cached_path = cx.create_rw_signal(None);

        let palette = Self {
            run_id_counter,
            main_split,
            run_id,
            workspace,
            status,
            index,
            preselect_index,
            items,
            filtered_items,
            input_editor,
            preview_editor,
            has_preview,
            input,
            kind,
            keypress,
            clicked_index,
            executed_commands: Rc::new(RefCell::new(HashMap::new())),
            executed_run_configs: Rc::new(RefCell::new(HashMap::new())),
            references,
            import_candidates,
            source_control,
            common,
            left_diff_path,
            file_chooser_directory: cached_path,
        };

        {
            let palette = palette.clone();
            let clicked_index = clicked_index.read_only();
            let index = index.write_only();
            cx.create_effect(move |_| {
                if let Some(clicked_index) = clicked_index.get() {
                    index.set(clicked_index);
                    palette.select();
                }
            });
        }

        {
            let palette = palette.clone();
            let doc = palette.input_editor.doc();
            let input = palette.input;
            let status = palette.status.read_only();
            let preset_kind = palette.kind.read_only();
            // Monitors when the palette's input changes, so that it can update the stored input
            // and kind of palette.
            cx.create_effect(move |last_input| {
                // TODO(minor, perf): this could have perf issues if the user accidentally pasted a huge amount of text into the palette.
                let new_input = doc.buffer.with(|buffer| buffer.to_string());

                let status = status.get_untracked();
                if status == PaletteStatus::Inactive {
                    // If the status is inactive, we set the input to None,
                    // so that when we actually run the palette, the input
                    // can be compared with this None.
                    return None;
                }

                let last_input = last_input.flatten();

                // If the input is not equivalent to the current input, or not initialized, then we
                // need to update the information about the palette.
                let changed = last_input.as_deref() != Some(new_input.as_str());

                if changed {
                    let new_kind = input
                        .try_update(|input| {
                            let kind = input.kind;
                            input.update_input(
                                new_input.clone(),
                                preset_kind.get_untracked(),
                            );
                            if last_input.is_none() || kind != input.kind {
                                Some(input.kind)
                            } else {
                                None
                            }
                        })
                        .unwrap();
                    if let Some(new_kind) = new_kind {
                        palette.run_inner(new_kind);
                    } else if input
                        .with_untracked(|i| i.kind == PaletteKind::WorkspaceSymbol)
                    {
                        palette.run_inner(PaletteKind::WorkspaceSymbol);
                    }
                }
                Some(new_input)
            });
        }

        {
            let palette = palette.clone();
            cx.create_effect(move |_| {
                let _ = palette.index.get();
                palette.preview();
            });
        }

        {
            let palette = palette.clone();
            cx.create_effect(move |_| {
                let focus = palette.common.focus.get();
                if focus != Focus::Palette
                    && palette.status.get_untracked() != PaletteStatus::Inactive
                {
                    palette.cancel();
                }
            });
        }

        palette
    }

    /// Start and focus the palette for the given kind.
    pub fn run(&self, kind: PaletteKind) {
        self.common.focus.set(Focus::Palette);
        self.status.set(PaletteStatus::Started);
        let symbol = kind.symbol();
        self.kind.set(kind);
        // Refresh the palette input with only the symbol prefix, losing old content.
        self.input_editor.doc().reload(Rope::from(symbol), true);
        self.input_editor
            .cursor()
            .update(|cursor| cursor.set_insert(Selection::caret(symbol.len())));
    }

    /// Get the placeholder text to use in the palette input field.
    pub fn placeholder_text(&self) -> &'static str {
        match self.kind.get() {
            PaletteKind::SshHost => {
                "Type [user@]host or select a previously connected workspace below"
            }
            PaletteKind::DiffFiles => {
                if self.left_diff_path.with(Option::is_some) {
                    "Select right file"
                } else {
                    "Seleft left file"
                }
            }
            _ => "",
        }
    }

    /// Execute the internal behavior of the palette for the given kind. This ignores updating and
    /// focusing the palette input.
    fn run_inner(&self, kind: PaletteKind) {
        self.has_preview.set(false);

        let run_id = self.run_id_counter.fetch_add(1, Ordering::Relaxed) + 1;
        self.run_id.set(run_id);

        match kind {
            PaletteKind::PaletteHelp => self.get_palette_help(),
            PaletteKind::File | PaletteKind::DiffFiles => {
                self.get_files();
            }
            PaletteKind::FileChooser => {
                self.get_files_in_file_chooser_dir();
            }
            PaletteKind::HelpAndFile => self.get_palette_help_and_file(),
            PaletteKind::Line => {
                self.get_lines();
            }
            PaletteKind::Command => {
                self.get_commands();
            }
            PaletteKind::Workspace => {
                self.get_workspaces();
            }
            PaletteKind::Reference => {
                self.get_references();
            }
            PaletteKind::DocumentSymbol => {
                self.get_document_symbols();
            }
            PaletteKind::WorkspaceSymbol => {
                self.get_workspace_symbols();
            }
            PaletteKind::SshHost => {
                self.get_ssh_hosts();
            }
            #[cfg(windows)]
            PaletteKind::WslHost => {
                self.get_wsl_hosts();
            }
            PaletteKind::RunAndDebug => {
                self.get_run_configs();
            }
            PaletteKind::BladeComponents => {
                self.get_blade_components();
            }
            PaletteKind::EnvConfigKeys => {
                self.set_route_items(crate::env_index::discover);
            }
            PaletteKind::Translations => {
                self.set_route_items(crate::lang_index::discover);
            }
            PaletteKind::Models => {
                self.set_route_items(crate::model_index::discover);
            }
            PaletteKind::Tests => {
                self.set_route_items(crate::test_index::discover);
            }
            PaletteKind::Migrations => {
                self.set_route_items(crate::migration_index::discover);
            }
            PaletteKind::Policies => {
                self.set_route_items(crate::policy_index::discover);
            }
            PaletteKind::ComponentUsages => {
                self.get_component_usages();
            }
            PaletteKind::BladeLayouts => {
                self.get_active_file_route_items(crate::blade_layouts::discover);
            }
            PaletteKind::FormRequests => {
                self.set_route_items(crate::form_request_index::discover);
            }
            PaletteKind::AppClasses => {
                self.set_route_items(crate::app_class_index::discover);
            }
            PaletteKind::LivewireUsages => {
                self.get_active_file_route_items(crate::livewire_usages::discover);
            }
            PaletteKind::ArtisanCommands => {
                self.set_route_items(crate::artisan_index::discover);
            }
            PaletteKind::ConfigProviders => {
                self.set_route_items(crate::config_provider_index::discover);
            }
            PaletteKind::LivewireMembers => {
                self.get_livewire_members();
            }
            PaletteKind::KeymapPresets => {
                self.get_keymap_presets();
            }
            PaletteKind::Worktrees => {
                self.get_worktrees();
            }
            PaletteKind::RemoveWorktree => {
                self.get_worktrees_for_removal();
            }
            PaletteKind::Walkthroughs => {
                self.get_walkthroughs();
            }
            PaletteKind::RecentFiles => {
                self.get_recent_files();
            }
            PaletteKind::Bookmarks => {
                self.get_bookmarks();
            }
            PaletteKind::TodoComments => {
                self.set_route_items(crate::todo_index::discover);
            }
            PaletteKind::CssClasses => {
                self.set_route_items(crate::tw_usage_index::discover);
            }
            PaletteKind::ViewUsages => {
                self.get_view_usages();
            }
            PaletteKind::Routes => {
                self.get_routes();
            }
            PaletteKind::RenameTag => {
                let items = crate::tag_wrap::TAGS
                    .iter()
                    .map(|tag| PaletteItem {
                        filter_text: tag.to_string(),
                        content: PaletteItemContent::RenameTag { tag: tag.to_string() },
                        score: 0,
                        indices: vec![],
                    })
                    .collect::<Vec<_>>();
                self.items.set(items.into_iter().collect());
            }
            PaletteKind::WrapTag => {
                let items = crate::tag_wrap::TAGS
                    .iter()
                    .map(|tag| PaletteItem {
                        filter_text: tag.to_string(),
                        content: PaletteItemContent::WrapTag { tag: tag.to_string() },
                        score: 0,
                        indices: vec![],
                    })
                    .collect::<Vec<_>>();
                self.items.set(items.into_iter().collect());
            }
            PaletteKind::ImportClass => {
                let items = self
                    .import_candidates
                    .get_untracked()
                    .into_iter()
                    .map(|fqcn| PaletteItem {
                        filter_text: fqcn.clone(),
                        content: PaletteItemContent::ImportClass { fqcn },
                        score: 0,
                        indices: vec![],
                    })
                    .collect::<Vec<_>>();
                self.items.set(items.into_iter().collect());
            }
            PaletteKind::ColorTheme => {
                self.get_color_themes();
            }
            PaletteKind::IconTheme => {
                self.get_icon_themes();
            }
            PaletteKind::Language => {
                self.get_languages();
            }
            PaletteKind::LineEnding => {
                self.get_line_endings();
            }
            PaletteKind::SCMReferences => {
                self.get_scm_references();
            }
            PaletteKind::GitLog => {
                self.get_git_log();
            }
            PaletteKind::GitFileLog => {
                self.get_git_file_log();
            }
            PaletteKind::GitCompare => {
                self.get_git_compare();
            }
            PaletteKind::TerminalProfile => self.get_terminal_profiles(),
        }
    }

    /// Initialize the palette with a list of the available palette kinds.
    fn get_palette_help(&self) {
        let items = self.get_palette_help_items();
        self.items.set(items);
    }

    fn get_files_in_file_chooser_dir(&self) {
        let input = self.file_chooser_directory.get_untracked();
        let items_set = self.items.write_only();
        let internal_command_sender = self.common.internal_command.clone();
        let file_chooser_directory_writer = self.file_chooser_directory.write_only();
        let send =
            create_ext_action(self.common.scope, move |result| match result {
                Ok(ProxyResponse::ReadDirResponse { items, dir }) => {
                    let mut palette_items = Vec::new();
                    let main_path = dir.path.clone();
                    palette_items.push(PaletteItem {
                        content: PaletteItemContent::ConfirmFileChooserEntry {
                            full_path: main_path.clone(),
                        },
                        filter_text: main_path
                            .file_name()
                            .unwrap_or(&OsString::from("/"))
                            .to_str()
                            .unwrap()
                            .to_string(),
                        score: 0,
                        indices: vec![],
                    });
                    if let Some(parent) = main_path.parent() {
                        palette_items.push(PaletteItem {
                            content: PaletteItemContent::FileChooserEntry {
                                path: parent.to_path_buf(),
                                full_path: parent.to_path_buf(),
                                is_dir: true,
                            },
                            filter_text: "..".to_string(),
                            score: 0,
                            indices: vec![],
                        });
                    }
                    for item in items {
                        palette_items.push(PaletteItem {
                            content: PaletteItemContent::FileChooserEntry {
                                path: item.path.clone(),
                                full_path: item.path.clone(),
                                is_dir: item.is_dir,
                            },
                            filter_text: item
                                .path
                                .file_name()
                                .unwrap()
                                .to_str()
                                .unwrap()
                                .to_string(),
                            score: 0,
                            indices: vec![],
                        });
                    }
                    // let item_len = palette_items.len();
                    items_set.set(palette_items.into());
                }
                _ => {
                    internal_command_sender.send(InternalCommand::ShowAlert {
                        title: format!("Error loading files."),
                        msg: format!("Could not load file picker."),
                        buttons: Vec::new(),
                    });
                    file_chooser_directory_writer.set(None);
                }
            });
        let input = match input {
            None => PathRequest::Home,
            Some(path) => PathRequest::Path(path),
        };
        self.common.proxy.read_dir(input, send);
    }

    fn get_palette_help_items(&self) -> Vector<PaletteItem> {
        PaletteKind::iter()
            .filter_map(|kind| {
                // Don't include PaletteHelp as the user is already here.
                (kind != PaletteKind::PaletteHelp)
                    .then(|| {
                        let symbol = kind.symbol();

                        // Only include palette kinds accessible by typing a prefix into the
                        // palette.
                        (kind == PaletteKind::File || !symbol.is_empty())
                            .then_some(kind)
                    })
                    .flatten()
            })
            .filter_map(|kind| kind.command().map(|cmd| (kind, cmd)))
            .map(|(kind, cmd)| {
                let description = kind.symbol().to_string()
                    + " "
                    + cmd.get_message().unwrap_or("");

                PaletteItem {
                    content: PaletteItemContent::PaletteHelp { cmd },
                    filter_text: description,
                    score: 0,
                    indices: vec![],
                }
            })
            .collect()
    }

    fn get_palette_help_and_file(&self) {
        let help_items: Vector<PaletteItem> = self.get_palette_help_items();
        self.get_files_and_prepend(Some(help_items));
    }

    // get the files in the current workspace
    // and prepend items if prepend is some
    // e.g. help_and_file
    fn get_files_and_prepend(&self, prepend: Option<im::Vector<PaletteItem>>) {
        let workspace = self.workspace.clone();
        let set_items = self.items.write_only();
        let send =
            create_ext_action(self.common.scope, move |items: Vec<PathBuf>| {
                let items = items
                    .into_iter()
                    .map(|full_path| {
                        // Strip the workspace prefix off the path, to avoid clutter
                        let path =
                            if let Some(workspace_path) = workspace.path.as_ref() {
                                full_path
                                    .strip_prefix(workspace_path)
                                    .unwrap_or(&full_path)
                                    .to_path_buf()
                            } else {
                                full_path.clone()
                            };
                        let filter_text = path.to_string_lossy().into_owned();
                        PaletteItem {
                            content: PaletteItemContent::File { path, full_path },
                            filter_text,
                            score: 0,
                            indices: Vec::new(),
                        }
                    })
                    .collect::<im::Vector<_>>();
                let mut new_items = im::Vector::new();
                if let Some(prepend) = prepend {
                    new_items.append(prepend);
                }
                new_items.append(items);
                set_items.set(new_items);
            });
        self.common.proxy.get_files(move |result| {
            if let Ok(ProxyResponse::GetFilesResponse { items }) = result {
                send(items);
            }
        });
    }

    /// Initialize the palette with the files in the current workspace.
    fn get_files(&self) {
        self.get_files_and_prepend(None);
    }

    /// Initialize the palette with the lines in the current document.
    fn get_lines(&self) {
        let editor = self.main_split.active_editor.get_untracked();
        let doc = match editor {
            Some(editor) => editor.doc(),
            None => {
                return;
            }
        };

        let buffer = doc.buffer.get_untracked();
        let last_line_number = buffer.last_line() + 1;
        let last_line_number_len = last_line_number.to_string().len();
        let items = buffer
            .text()
            .lines(0..buffer.len())
            .enumerate()
            .map(|(i, l)| {
                let line_number = i + 1;
                let text = format!(
                    "{}{} {}",
                    line_number,
                    vec![" "; last_line_number_len - line_number.to_string().len()]
                        .join(""),
                    l
                );
                PaletteItem {
                    content: PaletteItemContent::Line {
                        line: i,
                        content: text.clone(),
                    },
                    filter_text: text,
                    score: 0,
                    indices: vec![],
                }
            })
            .collect();
        self.items.set(items);
    }

    fn get_commands(&self) {
        const EXCLUDED_ITEMS: &[&str] = &["palette.command"];

        let items = self.keypress.with_untracked(|keypress| {
            // Get all the commands we've executed, and sort them by how recently they were
            // executed. Ignore commands without descriptions.
            let mut items: im::Vector<PaletteItem> = self
                .executed_commands
                .borrow()
                .iter()
                .sorted_by_key(|(_, i)| *i)
                .rev()
                .filter_map(|(key, _)| {
                    keypress.commands.get(key).and_then(|c| {
                        c.kind.desc().as_ref().map(|m| PaletteItem {
                            content: PaletteItemContent::Command { cmd: c.clone() },
                            filter_text: m.to_string(),
                            score: 0,
                            indices: vec![],
                        })
                    })
                })
                .collect();
            // Add all the rest of the commands, ignoring palette commands (because we're in it)
            // and commands that are sorted earlier due to being executed.
            items.extend(keypress.commands.iter().filter_map(|(_, c)| {
                if EXCLUDED_ITEMS.contains(&c.kind.str()) {
                    return None;
                }

                if self.executed_commands.borrow().contains_key(c.kind.str()) {
                    return None;
                }

                c.kind.desc().as_ref().map(|m| PaletteItem {
                    content: PaletteItemContent::Command { cmd: c.clone() },
                    filter_text: m.to_string(),
                    score: 0,
                    indices: vec![],
                })
            }));

            items
        });

        self.items.set(items);
    }

    /// Initialize the palette with all the available workspaces, local and remote.
    fn get_workspaces(&self) {
        let db: Arc<LapceDb> = use_context().unwrap();
        let workspaces = db.recent_workspaces().unwrap_or_default();

        let items = workspaces
            .into_iter()
            .filter_map(|w| {
                let text = w.path.as_ref()?.to_str()?.to_string();
                let filter_text = match &w.kind {
                    LapceWorkspaceType::Local => text,
                    LapceWorkspaceType::RemoteSSH(remote) => {
                        format!("[{remote}] {text}")
                    }
                    #[cfg(windows)]
                    LapceWorkspaceType::RemoteWSL(remote) => {
                        format!("[{remote}] {text}")
                    }
                };
                Some(PaletteItem {
                    content: PaletteItemContent::Workspace { workspace: w },
                    filter_text,
                    score: 0,
                    indices: vec![],
                })
            })
            .collect();

        self.items.set(items);
    }

    /// Initialize the list of references in the file, from the current editor location.
    fn get_references(&self) {
        let items = self
            .references
            .get_untracked()
            .into_iter()
            .map(|l| {
                let full_path = l.path.clone();
                let mut path = l.path.clone();
                if let Some(workspace_path) = self.workspace.path.as_ref() {
                    path = path
                        .strip_prefix(workspace_path)
                        .unwrap_or(&full_path)
                        .to_path_buf();
                }
                let filter_text = path.to_str().unwrap_or("").to_string();
                PaletteItem {
                    content: PaletteItemContent::Reference { path, location: l },
                    filter_text,
                    score: 0,
                    indices: vec![],
                }
            })
            .collect();

        self.items.set(items);
    }

    fn get_document_symbols(&self) {
        let editor = self.main_split.active_editor.get_untracked();
        let doc = match editor {
            Some(editor) => editor.doc(),
            None => {
                self.items.update(|items| items.clear());
                return;
            }
        };
        let path = doc
            .content
            .with_untracked(|content| content.path().cloned());
        let path = match path {
            Some(path) => path,
            None => {
                self.items.update(|items| items.clear());
                return;
            }
        };

        let set_items = self.items.write_only();
        let send = create_ext_action(self.common.scope, move |result| {
            if let Ok(ProxyResponse::GetDocumentSymbols { resp }) = result {
                let items = Self::format_document_symbol_resp(resp);
                set_items.set(items);
            } else {
                set_items.update(|items| items.clear());
            }
        });

        self.common.proxy.get_document_symbols(path, move |result| {
            send(result);
        });
    }

    fn format_document_symbol_resp(
        resp: DocumentSymbolResponse,
    ) -> im::Vector<PaletteItem> {
        match resp {
            DocumentSymbolResponse::Flat(symbols) => symbols
                .iter()
                .map(|s| {
                    let mut filter_text = s.name.clone();
                    if let Some(container_name) = s.container_name.as_ref() {
                        filter_text += container_name;
                    }
                    PaletteItem {
                        content: PaletteItemContent::DocumentSymbol {
                            kind: s.kind,
                            name: s.name.replace('\n', "↵"),
                            range: s.location.range,
                            container_name: s.container_name.clone(),
                        },
                        filter_text,
                        score: 0,
                        indices: Vec::new(),
                    }
                })
                .collect(),
            DocumentSymbolResponse::Nested(symbols) => {
                let mut items = im::Vector::new();
                for s in symbols {
                    Self::format_document_symbol(&mut items, None, s)
                }
                items
            }
        }
    }

    fn format_document_symbol(
        items: &mut im::Vector<PaletteItem>,
        parent: Option<String>,
        s: DocumentSymbol,
    ) {
        items.push_back(PaletteItem {
            content: PaletteItemContent::DocumentSymbol {
                kind: s.kind,
                name: s.name.replace('\n', "↵"),
                range: s.range,
                container_name: parent,
            },
            filter_text: s.name.clone(),
            score: 0,
            indices: Vec::new(),
        });
        if let Some(children) = s.children {
            let parent = Some(s.name.replace('\n', "↵"));
            for child in children {
                Self::format_document_symbol(items, parent.clone(), child);
            }
        }
    }

    fn get_workspace_symbols(&self) {
        let input = self.input.get_untracked().input;

        let set_items = self.items.write_only();
        let send = create_ext_action(self.common.scope, move |result| {
            if let Ok(ProxyResponse::GetWorkspaceSymbols { symbols }) = result {
                let items: im::Vector<PaletteItem> = symbols
                    .iter()
                    .map(|s| {
                        // TODO: Should we be using filter text?
                        let mut filter_text = s.name.clone();
                        if let Some(container_name) = s.container_name.as_ref() {
                            filter_text += container_name;
                        }
                        PaletteItem {
                            content: PaletteItemContent::WorkspaceSymbol {
                                kind: s.kind,
                                name: s.name.clone(),
                                location: EditorLocation {
                                    path: path_from_url(&s.location.uri),
                                    position: Some(EditorPosition::Position(
                                        s.location.range.start,
                                    )),
                                    scroll_offset: None,
                                    ignore_unconfirmed: false,
                                    same_editor_tab: false,
                                },
                                container_name: s.container_name.clone(),
                            },
                            filter_text,
                            score: 0,
                            indices: Vec::new(),
                        }
                    })
                    .collect();
                set_items.set(items);
            } else {
                set_items.update(|items| items.clear());
            }
        });

        self.common
            .proxy
            .get_workspace_symbols(input, move |result| {
                send(result);
            });
    }

    fn get_ssh_hosts(&self) {
        let db: Arc<LapceDb> = use_context().unwrap();
        let workspaces = db.recent_workspaces().unwrap_or_default();
        let mut hosts = HashSet::new();
        for workspace in workspaces.iter() {
            if let LapceWorkspaceType::RemoteSSH(host) = &workspace.kind {
                hosts.insert(host.clone());
            }
        }

        let items = hosts
            .iter()
            .map(|host| PaletteItem {
                content: PaletteItemContent::SshHost { host: host.clone() },
                filter_text: host.to_string(),
                score: 0,
                indices: vec![],
            })
            .collect();
        self.items.set(items);
    }

    #[cfg(windows)]
    fn get_wsl_hosts(&self) {
        use std::{os::windows::process::CommandExt, process};
        let cmd = process::Command::new("wsl")
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .arg("-l")
            .arg("-v")
            .stdout(process::Stdio::piped())
            .output();

        let distros = if let Ok(proc) = cmd {
            let distros = String::from_utf16(bytemuck::cast_slice(&proc.stdout))
                .unwrap_or_default()
                .lines()
                .skip(1)
                .filter_map(|line| {
                    let line = line.trim_start();
                    // let default = line.starts_with('*');
                    let name = line
                        .trim_start_matches('*')
                        .trim_start()
                        .split(' ')
                        .next()?;
                    Some(name.to_string())
                })
                .collect();

            distros
        } else {
            vec![]
        };

        let db: Arc<LapceDb> = use_context().unwrap();
        let workspaces = db.recent_workspaces().unwrap_or_default();
        let mut hosts = HashSet::new();
        for distro in distros {
            hosts.insert(distro);
        }

        for workspace in workspaces.iter() {
            if let LapceWorkspaceType::RemoteWSL(host) = &workspace.kind {
                hosts.insert(host.host.clone());
            }
        }

        let items = hosts
            .iter()
            .map(|host| PaletteItem {
                content: PaletteItemContent::WslHost {
                    host: crate::workspace::WslHost { host: host.clone() },
                },
                filter_text: host.to_string(),
                score: 0,
                indices: vec![],
            })
            .collect();
        self.items.set(items);
    }

    fn set_run_configs(&self, content: String) {
        let configs: Option<RunDebugConfigs> = toml::from_str(&content).ok();
        // Saved run.toml entries, then project scripts, then Xdebug presets;
        // a name already present wins.
        let all_configs =
            merged_run_configs(configs.map(|c| c.configs), self.workspace.path.as_deref());
        if all_configs.is_empty() {
            if let Some(path) = self.workspace.path.as_ref() {
                let path = path.join(".lapce").join("run.toml");
                self.common
                    .internal_command
                    .send(InternalCommand::OpenFile { path });
            }
        }

        let executed_run_configs = self.executed_run_configs.borrow();
        let mut items = Vec::new();
        {
            for config in &all_configs {
                // Listeners (empty program, e.g. wait-for-Xdebug) are Debug only.
                if !config.program.trim().is_empty() {
                    items.push((
                        executed_run_configs
                            .get(&(RunDebugMode::Run, config.name.clone())),
                        PaletteItem {
                            content: PaletteItemContent::RunAndDebug {
                                mode: RunDebugMode::Run,
                                config: config.clone(),
                            },
                            filter_text: format!(
                                "Run {} {} {}",
                                config.name,
                                config.program,
                                config.args.clone().unwrap_or_default().join(" ")
                            ),
                            score: 0,
                            indices: vec![],
                        },
                    ));
                }
                if config.ty.is_some() {
                    items.push((
                        executed_run_configs
                            .get(&(RunDebugMode::Debug, config.name.clone())),
                        PaletteItem {
                            content: PaletteItemContent::RunAndDebug {
                                mode: RunDebugMode::Debug,
                                config: config.clone(),
                            },
                            filter_text: format!(
                                "Debug {} {} {}",
                                config.name,
                                config.program,
                                config.args.clone().unwrap_or_default().join(" ")
                            ),
                            score: 0,
                            indices: vec![],
                        },
                    ));
                }
            }
        }

        items.sort_by_key(|(executed, _item)| std::cmp::Reverse(executed.copied()));
        self.items
            .set(items.into_iter().map(|(_, item)| item).collect());
    }

    fn get_routes(&self) {
        self.set_route_items(crate::route_index::discover);
    }

    fn get_blade_components(&self) {
        self.set_route_items(crate::component_index::discover);
    }

    fn get_component_usages(&self) {
        self.get_active_file_route_items(crate::component_usages::discover);
    }

    fn get_livewire_members(&self) {
        self.get_active_file_route_items(crate::livewire_members::discover);
    }

    fn get_view_usages(&self) {
        self.get_active_file_route_items(crate::view_usages::discover);
    }

    fn get_active_file_route_items(
        &self,
        discover: fn(&std::path::Path, &std::path::Path) -> Vec<crate::route_index::RouteTarget>,
    ) {
        let file = self
            .main_split
            .active_editor
            .get_untracked()
            .and_then(|e| e.doc().content.with_untracked(|c| c.path().cloned()));
        let (Some(root), Some(file)) = (self.workspace.path.clone(), file) else {
            self.items.set(im::Vector::new());
            return;
        };
        let items = discover(&root, &file)
            .into_iter()
            .map(|route| PaletteItem {
                content: PaletteItemContent::Route {
                    location: EditorLocation {
                        path: route.path,
                        position: Some(EditorPosition::Line(route.line)),
                        scroll_offset: None,
                        ignore_unconfirmed: false,
                        same_editor_tab: false,
                    },
                },
                filter_text: route.label,
                score: 0,
                indices: vec![],
            })
            .collect::<Vec<_>>();
        self.items.set(items.into_iter().collect());
    }

    fn set_route_items(
        &self,
        discover: fn(&std::path::Path) -> Vec<crate::route_index::RouteTarget>,
    ) {
        let items = self
            .workspace
            .path
            .as_deref()
            .map(discover)
            .unwrap_or_default()
            .into_iter()
            .map(|route| PaletteItem {
                content: PaletteItemContent::Route {
                    location: EditorLocation {
                        path: route.path,
                        position: Some(EditorPosition::Line(route.line)),
                        scroll_offset: None,
                        ignore_unconfirmed: false,
                        same_editor_tab: false,
                    },
                },
                filter_text: route.label,
                score: 0,
                indices: vec![],
            })
            .collect::<Vec<_>>();
        self.items.set(items.into_iter().collect());
    }

    fn get_run_configs(&self) {
        if let Some(workspace) = self.common.workspace.path.as_deref() {
            let run_toml = workspace.join(".lapce").join("run.toml");
            let (doc, new_doc) = self.main_split.get_doc(run_toml.clone(), None);
            if !new_doc {
                let content = doc.buffer.with_untracked(|b| b.to_string());
                self.set_run_configs(content);
            } else {
                let loaded = doc.loaded;
                let palette = self.clone();
                self.common.scope.create_effect(move |prev_loaded| {
                    if prev_loaded == Some(true) {
                        return true;
                    }

                    let loaded = loaded.get();
                    if loaded {
                        let content = doc.buffer.with_untracked(|b| b.to_string());
                        if content.is_empty() {
                            doc.reload(Rope::from(DEFAULT_RUN_TOML), false);
                        }
                        palette.set_run_configs(content);
                    }
                    loaded
                });
            }
        }
    }

    fn get_color_themes(&self) {
        let config = self.common.config.get_untracked();
        let items = config
            .color_theme_list()
            .iter()
            .map(|name| PaletteItem {
                content: PaletteItemContent::ColorTheme { name: name.clone() },
                filter_text: name.clone(),
                score: 0,
                indices: Vec::new(),
            })
            .collect();
        self.preselect_matching(
            &items,
            &self.common.config.get_untracked().color_theme.name,
        );
        self.items.set(items);
    }

    fn get_icon_themes(&self) {
        let config = self.common.config.get_untracked();
        let items = config
            .icon_theme_list()
            .iter()
            .map(|name| PaletteItem {
                content: PaletteItemContent::IconTheme { name: name.clone() },
                filter_text: name.clone(),
                score: 0,
                indices: Vec::new(),
            })
            .collect();
        self.preselect_matching(
            &items,
            &self.common.config.get_untracked().icon_theme.name,
        );
        self.items.set(items);
    }

    fn get_keymap_presets(&self) {
        let current = self.common.config.get_untracked().core.keymap_preset.clone();
        let current = crate::keypress::presets::effective(&current).to_string();
        let items: Vec<PaletteItem> = crate::keypress::presets::NAMES
            .iter()
            .map(|name| PaletteItem {
                content: PaletteItemContent::KeymapPreset { name: name.to_string() },
                filter_text: format!(
                    "{name}  {}{}",
                    crate::keypress::presets::describe(name),
                    if *name == current { "  (current)" } else { "" }
                ),
                score: 0,
                indices: Vec::new(),
            })
            .collect();
        if let Some(idx) = crate::keypress::presets::NAMES.iter().position(|n| *n == current) {
            self.preselect_index.set(Some(idx));
        }
        self.items.set(items.into_iter().collect());
    }

    /// `git worktree list --porcelain` for the current workspace,
    /// inline: it is a fast local read and this getter runs once when
    /// the palette kind opens, not per keystroke.
    fn get_worktrees(&self) {
        let Some(root) = self.workspace.path.clone() else {
            self.items.set(Vec::new().into_iter().collect());
            return;
        };
        let output = std::process::Command::new("git")
            .args(["worktree", "list", "--porcelain"])
            .current_dir(&root)
            .output();
        let entries = match output {
            Ok(o) if o.status.success() => crate::worktree::parse_worktree_list(
                &String::from_utf8_lossy(&o.stdout),
            ),
            _ => Vec::new(),
        };
        if entries.is_empty() {
            // A selectable-looking no-op row beats a blank list.
            self.items.set(
                std::iter::once(PaletteItem {
                    content: PaletteItemContent::Worktree {
                        path: root,
                        branch: None,
                        current: true,
                    },
                    filter_text: "No git worktrees found (is this a git repository?)"
                        .to_string(),
                    score: 0,
                    indices: Vec::new(),
                })
                .collect(),
            );
            return;
        }
        let current = root.canonicalize().unwrap_or_else(|_| root.clone());
        let mut preselect = None;
        let items: Vec<PaletteItem> = entries
            .into_iter()
            .enumerate()
            .map(|(i, e)| {
                let is_current = e
                    .path
                    .canonicalize()
                    .unwrap_or_else(|_| e.path.clone())
                    == current;
                if is_current {
                    preselect = Some(i);
                }
                // Bounded live dirty check (see MAX_DIRTY_CHECKS).
                let dirty = i < crate::worktree::MAX_DIRTY_CHECKS
                    && crate::worktree::worktree_dirty(&e.path);
                PaletteItem {
                    content: PaletteItemContent::Worktree {
                        path: e.path.clone(),
                        branch: e.branch.clone(),
                        current: is_current,
                    },
                    filter_text: crate::worktree::worktree_row_label(
                        e.branch.as_deref(),
                        &e.path,
                        is_current,
                        dirty,
                    ),
                    score: 0,
                    indices: Vec::new(),
                }
            })
            .collect();
        if let Some(idx) = preselect {
            self.preselect_index.set(Some(idx));
        }
        self.items.set(items.into_iter().collect());
    }

    /// Removal candidates: every worktree except the one this window
    /// has open (git cannot remove the worktree you stand in).
    fn get_worktrees_for_removal(&self) {
        let Some(root) = self.workspace.path.clone() else {
            self.items.set(Vec::new().into_iter().collect());
            return;
        };
        let output = std::process::Command::new("git")
            .args(["worktree", "list", "--porcelain"])
            .current_dir(&root)
            .output();
        let entries = match output {
            Ok(o) if o.status.success() => crate::worktree::parse_worktree_list(
                &String::from_utf8_lossy(&o.stdout),
            ),
            _ => Vec::new(),
        };
        let current = root.canonicalize().unwrap_or_else(|_| root.clone());
        let items: Vec<PaletteItem> = entries
            .into_iter()
            .filter(|e| {
                e.path.canonicalize().unwrap_or_else(|_| e.path.clone())
                    != current
            })
            .enumerate()
            .map(|(i, e)| {
                // The badge that matters here: dirty rows are the ones
                // git will refuse to remove.
                let dirty = i < crate::worktree::MAX_DIRTY_CHECKS
                    && crate::worktree::worktree_dirty(&e.path);
                PaletteItem {
                    content: PaletteItemContent::WorktreeRemove {
                        path: e.path.clone(),
                        branch: e.branch.clone(),
                    },
                    filter_text: crate::worktree::worktree_row_label(
                        e.branch.as_deref(),
                        &e.path,
                        false,
                        dirty,
                    ),
                    score: 0,
                    indices: Vec::new(),
                }
            })
            .collect();
        if items.is_empty() {
            // Explanatory no-op row (the plain Worktree content is a
            // no-op on select when marked current).
            self.items.set(
                std::iter::once(PaletteItem {
                    content: PaletteItemContent::Worktree {
                        path: root,
                        branch: None,
                        current: true,
                    },
                    filter_text: "No other worktrees to remove.".to_string(),
                    score: 0,
                    indices: Vec::new(),
                })
                .collect(),
            );
            return;
        }
        self.items.set(items.into_iter().collect());
    }

    /// Line bookmarks of the workspace, sorted by path then line. Local
    /// workspaces drop entries whose file no longer exists (the saved list is
    /// left alone); remote ones show everything.
    fn get_bookmarks(&self) {
        let root = self.workspace.path.clone();
        let local = self.workspace.kind.is_local();
        let items: Vec<PaletteItem> = self
            .main_split
            .bookmarks
            .get_untracked()
            .into_iter()
            .filter(|bookmark| !local || bookmark.path.is_file())
            .map(|bookmark| {
                // Local files: show the line's text and clamp a line that is
                // now past the end of the file.
                let (line, text) = if local {
                    crate::bookmarks::peek_line(&bookmark.path, bookmark.line)
                        .unwrap_or((bookmark.line, String::new()))
                } else {
                    (bookmark.line, String::new())
                };
                let shown = root
                    .as_ref()
                    .and_then(|root| bookmark.path.strip_prefix(root).ok())
                    .unwrap_or(&bookmark.path)
                    .display()
                    .to_string();
                PaletteItem {
                    content: PaletteItemContent::Route {
                        location: EditorLocation {
                            path: bookmark.path.clone(),
                            position: Some(EditorPosition::Line(line)),
                            scroll_offset: None,
                            ignore_unconfirmed: false,
                            same_editor_tab: false,
                        },
                    },
                    filter_text: format!("{shown}:{}  {text}", line + 1),
                    score: 0,
                    indices: Vec::new(),
                }
            })
            .collect();
        self.items.set(items.into_iter().collect());
    }

    /// Files that were active in an editor, most recent first, except the file
    /// that is active right now, which goes last so Enter jumps to the previous
    /// one, as in other IDEs.
    fn get_recent_files(&self) {
        let root = self.workspace.path.clone();
        // `is_file` only sees the local disk: in an SSH/WSL workspace it would
        // drop every entry, so the existence check is skipped there.
        let local = self.workspace.kind.is_local();
        let current = self.main_split.active_editor.get_untracked().and_then(
            |editor| editor.doc().content.with_untracked(|c| c.path().cloned()),
        );
        let mut paths = self.main_split.recent_files.get_untracked();
        if let Some(current) = current {
            if let Some(index) = paths.iter().position(|path| path == &current) {
                let current = paths.remove(index);
                paths.push(current);
            }
        }
        let items: Vec<PaletteItem> = paths
            .into_iter()
            .filter(|full_path| !local || full_path.is_file())
            .map(|full_path| {
                let path = root
                    .as_ref()
                    .and_then(|root| full_path.strip_prefix(root).ok())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| full_path.clone());
                PaletteItem {
                    filter_text: path.to_string_lossy().into_owned(),
                    content: PaletteItemContent::File { path, full_path },
                    score: 0,
                    indices: Vec::new(),
                }
            })
            .collect();
        self.items.set(items.into_iter().collect());
    }

    /// Exported walkthroughs (.lapce/walkthroughs/*.md, item 155),
    /// newest first: the names are timestamped, so name order is time
    /// order. Plain File items, so select opens them in the editor and
    /// the standard file rendering applies. Capped at 50; a workspace
    /// with no exports gets an empty list.
    fn get_walkthroughs(&self) {
        let Some(root) = self.workspace.path.clone() else {
            self.items.set(Vec::new().into_iter().collect());
            return;
        };
        let dir = root.join(".lapce").join("walkthroughs");
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        name.ends_with(".md").then_some(name)
                    })
                    .collect()
            })
            .unwrap_or_default();
        names.sort_unstable_by(|a, b| b.cmp(a));
        names.truncate(50);
        let items: Vec<PaletteItem> = names
            .into_iter()
            .map(|name| {
                let rel = PathBuf::from(".lapce").join("walkthroughs").join(&name);
                let full_path = root.join(&rel);
                PaletteItem {
                    content: PaletteItemContent::File { path: rel, full_path },
                    filter_text: name,
                    score: 0,
                    indices: Vec::new(),
                }
            })
            .collect();
        self.items.set(items.into_iter().collect());
    }

    fn get_languages(&self) {
        let langs = LapceLanguage::languages();
        let items = langs
            .iter()
            .map(|lang| PaletteItem {
                content: PaletteItemContent::Language {
                    name: lang.to_string(),
                },
                filter_text: lang.to_string(),
                score: 0,
                indices: Vec::new(),
            })
            .collect();
        if let Some(editor) = self.main_split.active_editor.get_untracked() {
            let doc = editor.doc();
            let language =
                doc.syntax().with_untracked(|syntax| syntax.language.name());
            self.preselect_matching(&items, language);
        }
        self.items.set(items);
    }

    fn get_line_endings(&self) {
        let items = [LineEnding::Lf, LineEnding::CrLf]
            .iter()
            .map(|l| PaletteItem {
                content: PaletteItemContent::LineEnding { kind: *l },
                filter_text: l.as_str().to_string(),
                score: 0,
                indices: Vec::new(),
            })
            .collect();
        if let Some(editor) = self.main_split.active_editor.get_untracked() {
            let doc = editor.doc();
            let line_ending = doc.line_ending();
            self.preselect_matching(&items, line_ending.as_str());
        }
        self.items.set(items);
    }

    /// Recent commits for the Git History palette. Runs `git log`
    /// synchronously: bounded at 200 entries and typically tens of
    /// milliseconds, but it does block the palette open on a cold
    /// cache - an async fill (references-lane signal) is the known
    /// follow-up if this ever feels sticky.
    fn get_git_log(&self) {
        let entries = self
            .workspace
            .path
            .as_ref()
            .map(|root| crate::worktree::git_log_lines(root).unwrap_or_default())
            .unwrap_or_default();
        let items: im::Vector<PaletteItem> = entries
            .into_iter()
            .map(|(sha, display)| PaletteItem {
                content: PaletteItemContent::GitLogEntry { sha },
                filter_text: display,
                score: 0,
                indices: Vec::new(),
            })
            .collect();
        self.items.set(items);
    }

    /// Commits that touched the active file (`git log --follow`).
    /// Empty when there is no folder or the active editor is not a
    /// file inside it.
    fn get_git_file_log(&self) {
        let rows = (|| {
            let root = self.workspace.path.as_ref()?;
            let editor = self.main_split.active_editor.get_untracked()?;
            let path = editor.doc().content.get_untracked().path().cloned()?;
            let rel = path.strip_prefix(root).ok()?.to_path_buf();
            let entries =
                crate::worktree::git_log_lines_for_path(root, &rel).ok()?;
            Some((rel, entries))
        })();
        let items: im::Vector<PaletteItem> = rows
            .map(|(rel, entries)| {
                entries
                    .into_iter()
                    .map(|(sha, display)| PaletteItem {
                        content: PaletteItemContent::GitFileLogEntry {
                            sha,
                            path: rel.clone(),
                        },
                        filter_text: display,
                        score: 0,
                        indices: Vec::new(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.items.set(items);
    }

    /// Branches and tags to compare the working tree against.
    fn get_git_compare(&self) {
        let branches = self.source_control.branches.get_untracked();
        let tags = self.source_control.tags.get_untracked();
        let items: im::Vector<PaletteItem> = branches
            .into_iter()
            .chain(tags.into_iter())
            .map(|name| name.to_owned())
            .filter(|name| crate::worktree::is_safe_ref(name))
            .map(|name| PaletteItem {
                content: PaletteItemContent::GitCompareRef { name: name.clone() },
                filter_text: name,
                score: 0,
                indices: Vec::new(),
            })
            .collect();
        self.items.set(items);
    }

    fn get_scm_references(&self) {
        let branches = self.source_control.branches.get_untracked();
        let tags = self.source_control.tags.get_untracked();
        let mut items: im::Vector<PaletteItem> = im::Vector::new();
        for refs in branches.into_iter() {
            items.push_back(PaletteItem {
                content: PaletteItemContent::SCMReference {
                    name: refs.to_owned(),
                },
                filter_text: refs.to_owned(),
                score: 0,
                indices: Vec::new(),
            });
        }
        for refs in tags.into_iter() {
            items.push_back(PaletteItem {
                content: PaletteItemContent::SCMReference {
                    name: refs.to_owned(),
                },
                filter_text: refs.to_owned(),
                score: 0,
                indices: Vec::new(),
            });
        }
        self.items.set(items);
    }

    fn get_terminal_profiles(&self) {
        let profiles = self.common.config.get().terminal.profiles.clone();
        let mut items: im::Vector<PaletteItem> = im::Vector::new();

        for (name, profile) in profiles.into_iter() {
            let uri = match lsp_types::Url::parse(&format!(
                "file://{}",
                profile.workdir.unwrap_or_default().display()
            )) {
                Ok(v) => Some(v),
                Err(e) => {
                    error!("Failed to parse uri: {e}");
                    None
                }
            };

            items.push_back(PaletteItem {
                content: PaletteItemContent::TerminalProfile {
                    name: name.to_owned(),
                    profile: lapce_rpc::terminal::TerminalProfile {
                        name: name.to_owned(),
                        command: profile.command,
                        arguments: profile.arguments,
                        workdir: uri,
                        environment: profile.environment,
                    },
                },
                filter_text: name.to_owned(),
                score: 0,
                indices: Vec::new(),
            });
        }

        self.items.set(items);
    }

    fn preselect_matching(&self, items: &im::Vector<PaletteItem>, matching: &str) {
        let Some((idx, _)) = items
            .iter()
            .find_position(|item| item.filter_text == matching)
        else {
            return;
        };

        self.preselect_index.set(Some(idx));
    }

    fn select(&self) {
        let index = self.index.get_untracked();
        let items = self.filtered_items.get_untracked();
        let typed = self.input.get_untracked().input;
        let kind = self.kind.get_untracked();
        self.close();
        // Wrap/Rename Tag: when nothing in the list matches, the typed text
        // is the tag (Wrap also accepts attributes: `div class="card"`).
        if items.is_empty() && !typed.trim().is_empty() {
            if let Some(editor) = self.main_split.active_editor.get_untracked() {
                match kind {
                    PaletteKind::WrapTag => {
                        editor.wrap_in_tag(typed.trim());
                    }
                    PaletteKind::RenameTag => {
                        editor.rename_tag(typed.trim());
                    }
                    _ => {}
                }
            }
            return;
        }
        if let Some(item) = items.get(index) {
            match &item.content {
                PaletteItemContent::PaletteHelp { cmd } => {
                    let cmd = LapceCommand {
                        kind: CommandKind::Workbench(cmd.clone()),
                        data: None,
                    };

                    self.common.lapce_command.send(cmd);
                }
                PaletteItemContent::File { full_path, .. } => {
                    if self.kind.get_untracked() == PaletteKind::DiffFiles {
                        if let Some(left_path) =
                            self.left_diff_path.try_update(Option::take).flatten()
                        {
                            self.common.internal_command.send(
                                InternalCommand::OpenDiffFiles {
                                    left_path,
                                    right_path: full_path.clone(),
                                },
                            );
                        } else {
                            self.left_diff_path.set(Some(full_path.clone()));
                            self.run(PaletteKind::DiffFiles);
                        }
                    } else {
                        self.common.internal_command.send(
                            InternalCommand::OpenFile {
                                path: full_path.clone(),
                            },
                        );
                    }
                }
                PaletteItemContent::FileChooserEntry {
                    full_path, is_dir, ..
                } => {
                    if *is_dir {
                        self.file_chooser_directory.set(Some(full_path.clone()));
                        self.run(PaletteKind::FileChooser);
                    } else {
                        self.common.internal_command.send(
                            InternalCommand::OpenFile {
                                path: full_path.clone(),
                            },
                        );
                    }
                }
                PaletteItemContent::ConfirmFileChooserEntry {
                    full_path, ..
                } => {
                    let kind = self.workspace.kind.clone();
                    let workspace = LapceWorkspace {
                        kind,
                        path: Some(full_path.clone()),
                        last_open: std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap()
                            .as_secs(),
                    };
                    self.common
                        .window_common
                        .window_command
                        .send(WindowCommand::SetWorkspace { workspace });
                }
                PaletteItemContent::Line { line, .. } => {
                    let editor = self.main_split.active_editor.get_untracked();
                    let doc = match editor {
                        Some(editor) => editor.doc(),
                        None => {
                            return;
                        }
                    };
                    let path = doc
                        .content
                        .with_untracked(|content| content.path().cloned());
                    let path = match path {
                        Some(path) => path,
                        None => return,
                    };
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path,
                                position: Some(EditorPosition::Line(*line)),
                                scroll_offset: None,
                                ignore_unconfirmed: false,
                                same_editor_tab: false,
                            },
                        },
                    );
                }
                PaletteItemContent::Command { cmd } => {
                    self.common.lapce_command.send(cmd.clone());
                }
                PaletteItemContent::Workspace { workspace } => {
                    self.common.window_common.window_command.send(
                        WindowCommand::SetWorkspace {
                            workspace: workspace.clone(),
                        },
                    );
                }
                PaletteItemContent::Reference { location, .. }
                | PaletteItemContent::Route { location } => {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: location.clone(),
                        },
                    );
                }
                PaletteItemContent::RenameTag { tag } => {
                    if let Some(editor) = self.main_split.active_editor.get_untracked()
                    {
                        editor.rename_tag(tag);
                    }
                }
                PaletteItemContent::WrapTag { tag } => {
                    if let Some(editor) = self.main_split.active_editor.get_untracked()
                    {
                        editor.wrap_in_tag(tag);
                    }
                }
                PaletteItemContent::ImportClass { fqcn } => {
                    if let Some(editor) = self.main_split.active_editor.get_untracked()
                    {
                        editor.import_php_class(fqcn);
                    }
                }
                PaletteItemContent::SshHost { host } => {
                    self.common.window_common.window_command.send(
                        WindowCommand::SetWorkspace {
                            workspace: LapceWorkspace {
                                kind: LapceWorkspaceType::RemoteSSH(host.clone()),
                                path: None,
                                last_open: 0,
                            },
                        },
                    );
                }
                #[cfg(windows)]
                PaletteItemContent::WslHost { host } => {
                    self.common.window_common.window_command.send(
                        WindowCommand::SetWorkspace {
                            workspace: LapceWorkspace {
                                kind: LapceWorkspaceType::RemoteWSL(host.clone()),
                                path: None,
                                last_open: 0,
                            },
                        },
                    );
                }
                PaletteItemContent::DocumentSymbol { range, .. } => {
                    let editor = self.main_split.active_editor.get_untracked();
                    let doc = match editor {
                        Some(editor) => editor.doc(),
                        None => {
                            return;
                        }
                    };
                    let path = doc
                        .content
                        .with_untracked(|content| content.path().cloned());
                    let path = match path {
                        Some(path) => path,
                        None => return,
                    };
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path,
                                position: Some(EditorPosition::Position(
                                    range.start,
                                )),
                                scroll_offset: None,
                                ignore_unconfirmed: false,
                                same_editor_tab: false,
                            },
                        },
                    );
                }
                PaletteItemContent::WorkspaceSymbol { location, .. } => {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: location.clone(),
                        },
                    );
                }
                PaletteItemContent::RunAndDebug { mode, config } => {
                    self.common.internal_command.send(
                        InternalCommand::RunAndDebug {
                            mode: *mode,
                            config: config.clone(),
                        },
                    );
                }
                PaletteItemContent::ColorTheme { name } => self
                    .common
                    .internal_command
                    .send(InternalCommand::SetColorTheme {
                        name: name.clone(),
                        save: true,
                    }),
                PaletteItemContent::IconTheme { name } => self
                    .common
                    .internal_command
                    .send(InternalCommand::SetIconTheme {
                        name: name.clone(),
                        save: true,
                    }),
                PaletteItemContent::KeymapPreset { name } => self
                    .common
                    .internal_command
                    .send(InternalCommand::SetKeymapPreset { name: name.clone() }),
                PaletteItemContent::Worktree { path, current, .. } => {
                    if !current {
                        self.common.window_common.window_command.send(
                            WindowCommand::NewWorkspaceTab {
                                workspace: LapceWorkspace {
                                    kind: LapceWorkspaceType::Local,
                                    path: Some(path.clone()),
                                    last_open: 0,
                                },
                                end: true,
                            },
                        );
                    }
                }
                PaletteItemContent::WorktreeRemove { path, branch } => self
                    .common
                    .internal_command
                    .send(InternalCommand::RemoveWorktree {
                        path: path.clone(),
                        branch: branch.clone(),
                    }),
                PaletteItemContent::Language { name } => {
                    let editor = self.main_split.active_editor.get_untracked();
                    let doc = match editor {
                        Some(editor) => editor.doc(),
                        None => {
                            return;
                        }
                    };
                    if name.is_empty() || name.to_lowercase().eq("plain text") {
                        doc.set_syntax(Syntax::plaintext())
                    } else {
                        let lang = match LapceLanguage::from_name(name) {
                            Some(v) => v,
                            None => return,
                        };
                        doc.set_language(lang);
                    }
                    doc.trigger_syntax_change(None);
                }
                PaletteItemContent::LineEnding { kind } => {
                    let Some(editor) = self.main_split.active_editor.get_untracked()
                    else {
                        return;
                    };
                    let doc = editor.doc();

                    doc.buffer.update(|buffer| {
                        buffer.set_line_ending(*kind);
                    });
                }
                PaletteItemContent::GitLogEntry { sha } => {
                    self.common
                        .lapce_command
                        .send(crate::command::LapceCommand {
                        kind: CommandKind::Workbench(
                            crate::command::LapceWorkbenchCommand::ShowGitCommit,
                        ),
                        data: Some(serde_json::json!(sha.to_owned())),
                    });
                }
                PaletteItemContent::GitFileLogEntry { sha, path } => {
                    self.common
                        .lapce_command
                        .send(crate::command::LapceCommand {
                            kind: CommandKind::Workbench(
                                crate::command::LapceWorkbenchCommand::ShowGitFileCommit,
                            ),
                            data: Some(serde_json::json!({
                                "sha": sha,
                                "path": path.to_string_lossy(),
                            })),
                        });
                }
                PaletteItemContent::GitCompareRef { name } => {
                    self.common
                        .lapce_command
                        .send(crate::command::LapceCommand {
                            kind: CommandKind::Workbench(
                                crate::command::LapceWorkbenchCommand::ShowGitRefDiff,
                            ),
                            data: Some(serde_json::json!(name.to_owned())),
                        });
                }
                PaletteItemContent::SCMReference { name } => {
                    self.common
                        .lapce_command
                        .send(crate::command::LapceCommand {
                        kind: CommandKind::Workbench(
                            crate::command::LapceWorkbenchCommand::CheckoutReference,
                        ),
                        data: Some(serde_json::json!(name.to_owned())),
                    });
                }
                PaletteItemContent::SCMCreateBranch { name } => {
                    self.common
                        .lapce_command
                        .send(crate::command::LapceCommand {
                        kind: CommandKind::Workbench(
                            crate::command::LapceWorkbenchCommand::CreateBranch,
                        ),
                        data: Some(serde_json::json!(name.to_owned())),
                    });
                }
                PaletteItemContent::TerminalProfile { name: _, profile } => self
                    .common
                    .internal_command
                    .send(InternalCommand::NewTerminal {
                        profile: Some(profile.to_owned()),
                    }),
            }
        } else if self.kind.get_untracked() == PaletteKind::SshHost {
            let input = self.input.with_untracked(|input| input.input.clone());
            let ssh = SshHost::from_string(&input);
            self.common.window_common.window_command.send(
                WindowCommand::SetWorkspace {
                    workspace: LapceWorkspace {
                        kind: LapceWorkspaceType::RemoteSSH(ssh),
                        path: None,
                        last_open: 0,
                    },
                },
            );
        }
    }

    /// Update the preview for the currently active palette item, if it has one.
    fn preview(&self) {
        if self.status.get_untracked() == PaletteStatus::Inactive {
            return;
        }

        let index = self.index.get_untracked();
        let items = self.filtered_items.get_untracked();
        if let Some(item) = items.get(index) {
            match &item.content {
                PaletteItemContent::PaletteHelp { .. } => {}
                PaletteItemContent::File { .. } => {}
                PaletteItemContent::FileChooserEntry { .. } => {}
                PaletteItemContent::ConfirmFileChooserEntry { .. } => {}
                PaletteItemContent::Line { line, .. } => {
                    self.has_preview.set(true);
                    let editor = self.main_split.active_editor.get_untracked();
                    let doc = match editor {
                        Some(editor) => editor.doc(),
                        None => {
                            return;
                        }
                    };
                    let path = doc
                        .content
                        .with_untracked(|content| content.path().cloned());
                    let path = match path {
                        Some(path) => path,
                        None => return,
                    };
                    self.preview_editor.update_doc(doc);
                    self.preview_editor.go_to_location(
                        EditorLocation {
                            path,
                            position: Some(EditorPosition::Line(*line)),
                            scroll_offset: None,
                            ignore_unconfirmed: false,
                            same_editor_tab: false,
                        },
                        false,
                        None,
                    );
                }
                PaletteItemContent::Command { .. } => {}
                PaletteItemContent::Workspace { .. } => {}
                PaletteItemContent::RunAndDebug { .. } => {}
                PaletteItemContent::SshHost { .. } => {}
                #[cfg(windows)]
                PaletteItemContent::WslHost { .. } => {}
                PaletteItemContent::Language { .. } => {}
                PaletteItemContent::LineEnding { .. } => {}
                PaletteItemContent::ImportClass { .. } => {}
                PaletteItemContent::WrapTag { .. } => {}
                PaletteItemContent::RenameTag { .. } => {}
                PaletteItemContent::Reference { location, .. }
                | PaletteItemContent::Route { location } => {
                    self.has_preview.set(true);
                    let (doc, new_doc) =
                        self.main_split.get_doc(location.path.clone(), None);
                    self.preview_editor.update_doc(doc);
                    self.preview_editor.go_to_location(
                        location.clone(),
                        new_doc,
                        None,
                    );
                }
                PaletteItemContent::DocumentSymbol { range, .. } => {
                    self.has_preview.set(true);
                    let editor = self.main_split.active_editor.get_untracked();
                    let doc = match editor {
                        Some(editor) => editor.doc(),
                        None => {
                            return;
                        }
                    };
                    let path = doc
                        .content
                        .with_untracked(|content| content.path().cloned());
                    let path = match path {
                        Some(path) => path,
                        None => return,
                    };
                    self.preview_editor.update_doc(doc);
                    self.preview_editor.go_to_location(
                        EditorLocation {
                            path,
                            position: Some(EditorPosition::Position(range.start)),
                            scroll_offset: None,
                            ignore_unconfirmed: false,
                            same_editor_tab: false,
                        },
                        false,
                        None,
                    );
                }
                PaletteItemContent::WorkspaceSymbol { location, .. } => {
                    self.has_preview.set(true);
                    let (doc, new_doc) =
                        self.main_split.get_doc(location.path.clone(), None);
                    self.preview_editor.update_doc(doc);
                    self.preview_editor.go_to_location(
                        location.clone(),
                        new_doc,
                        None,
                    );
                }
                PaletteItemContent::ColorTheme { name } => self
                    .common
                    .internal_command
                    .send(InternalCommand::SetColorTheme {
                        name: name.clone(),
                        save: false,
                    }),
                PaletteItemContent::IconTheme { name } => self
                    .common
                    .internal_command
                    .send(InternalCommand::SetIconTheme {
                        name: name.clone(),
                        save: false,
                    }),
                PaletteItemContent::SCMReference { .. } => {}
                PaletteItemContent::GitLogEntry { .. } => {}
                PaletteItemContent::GitFileLogEntry { .. } => {}
                PaletteItemContent::GitCompareRef { .. } => {}
                PaletteItemContent::SCMCreateBranch { .. } => {}
                PaletteItemContent::TerminalProfile { .. } => {}
                PaletteItemContent::KeymapPreset { .. } => {}
                PaletteItemContent::Worktree { .. } => {}
                PaletteItemContent::WorktreeRemove { .. } => {}
            }
        }
    }

    /// Cancel the palette, doing cleanup specific to the palette kind.
    fn cancel(&self) {
        if let PaletteKind::ColorTheme | PaletteKind::IconTheme =
            self.kind.get_untracked()
        {
            // TODO(minor): We don't really need to reload the *entire config* here!
            self.common
                .internal_command
                .send(InternalCommand::ReloadConfig);
        }

        self.left_diff_path.set(None);
        self.close();
    }

    /// Close the palette, reverting focus back to the workbench.
    fn close(&self) {
        self.status.set(PaletteStatus::Inactive);
        if self.common.focus.get_untracked() == Focus::Palette {
            self.common.focus.set(Focus::Workbench);
        }
        self.has_preview.set(false);
        self.items.update(|items| items.clear());
        self.input_editor.doc().reload(Rope::from(""), true);
        self.input_editor
            .cursor()
            .update(|cursor| cursor.set_insert(Selection::caret(0)));
    }

    /// Move to the next entry in the palette list, wrapping around if needed.
    fn next(&self) {
        let index = self.index.get_untracked();
        let len = self.filtered_items.with_untracked(|i| i.len());
        let new_index = Movement::Down.update_index(index, len, 1, true);
        self.index.set(new_index);
    }

    /// Move to the previous entry in the palette list, wrapping around if needed.
    fn previous(&self) {
        let index = self.index.get_untracked();
        let len = self.filtered_items.with_untracked(|i| i.len());
        let new_index = Movement::Up.update_index(index, len, 1, true);
        self.index.set(new_index);
    }

    fn next_page(&self) {
        // TODO: implement
    }

    fn previous_page(&self) {
        // TODO: implement
    }

    fn run_focus_command(&self, cmd: &FocusCommand) -> CommandExecuted {
        match cmd {
            FocusCommand::ModalClose => {
                self.cancel();
            }
            FocusCommand::ListNext => {
                self.next();
            }
            FocusCommand::ListNextPage => {
                self.next_page();
            }
            FocusCommand::ListPrevious => {
                self.previous();
            }
            FocusCommand::ListPreviousPage => {
                self.previous_page();
            }
            FocusCommand::ListSelect => {
                self.select();
            }
            _ => return CommandExecuted::No,
        }
        CommandExecuted::Yes
    }

    /// VS Code-style "Create new branch" row for the SCM references
    /// palette: appended when the typed name is not an existing branch
    /// or tag. The filter text ends with the raw input so the fuzzy
    /// matcher always keeps the row visible while typing.
    fn with_create_branch_item(
        input: &str,
        items: &im::Vector<PaletteItem>,
    ) -> im::Vector<PaletteItem> {
        let name = input.trim();
        if name.is_empty() {
            return items.clone();
        }
        let exists = items.iter().any(|item| {
            matches!(
                &item.content,
                PaletteItemContent::SCMReference { name: existing }
                if existing.as_str() == name
            )
        });
        if exists {
            return items.clone();
        }
        let mut items = items.clone();
        items.push_back(PaletteItem {
            content: PaletteItemContent::SCMCreateBranch {
                name: name.to_string(),
            },
            filter_text: format!("Create new branch '{name}'"),
            score: 0,
            indices: Vec::new(),
        });
        items
    }

    fn filter_items(
        run_id: Arc<AtomicU64>,
        current_run_id: u64,
        input: &str,
        items: im::Vector<PaletteItem>,
        matcher: &mut nucleo::Matcher,
    ) -> Option<im::Vector<PaletteItem>> {
        if input.is_empty() {
            return Some(items);
        }

        let pattern = nucleo::pattern::Pattern::parse(
            input,
            nucleo::pattern::CaseMatching::Ignore,
            nucleo::pattern::Normalization::Smart,
        );

        // NOTE: We collect into a Vec to sort as we are hitting a worst-case behavior in
        // `im::Vector` that can lead to a stack overflow!
        let mut filtered_items = Vec::new();
        let mut indices = Vec::new();
        let mut filter_text_buf = Vec::new();
        for i in &items {
            // If the run id has ever changed, then we'll just bail out of this filtering to avoid
            // wasting effort. This would happen, for example, on the user continuing to type.
            if run_id.load(std::sync::atomic::Ordering::Acquire) != current_run_id {
                return None;
            }

            indices.clear();
            filter_text_buf.clear();
            let filter_text = Utf32Str::new(&i.filter_text, &mut filter_text_buf);
            if let Some(score) = pattern.indices(filter_text, matcher, &mut indices)
            {
                let mut item = i.clone();
                item.score = score;
                item.indices = indices.iter().map(|i| *i as usize).collect();
                filtered_items.push(item);
            }
        }

        filtered_items.sort_by(|a, b| {
            let order = b.score.cmp(&a.score);
            match order {
                std::cmp::Ordering::Equal => a.filter_text.cmp(&b.filter_text),
                _ => order,
            }
        });

        if run_id.load(std::sync::atomic::Ordering::Acquire) != current_run_id {
            return None;
        }
        Some(filtered_items.into())
    }

    fn update_process(
        run_id: Arc<AtomicU64>,
        receiver: Receiver<(u64, String, im::Vector<PaletteItem>, Option<usize>)>,
        resp_tx: Sender<(u64, String, im::Vector<PaletteItem>, Option<usize>)>,
    ) {
        fn receive_batch(
            receiver: &Receiver<(
                u64,
                String,
                im::Vector<PaletteItem>,
                Option<usize>,
            )>,
        ) -> Result<(u64, String, im::Vector<PaletteItem>, Option<usize>)> {
            let (mut run_id, mut input, mut items, mut preselect_index) =
                receiver.recv()?;
            loop {
                match receiver.try_recv() {
                    Ok(update) => {
                        run_id = update.0;
                        input = update.1;
                        items = update.2;
                        preselect_index = update.3;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
            Ok((run_id, input, items, preselect_index))
        }

        let mut matcher =
            nucleo::Matcher::new(nucleo::Config::DEFAULT.match_paths());
        loop {
            if let Ok((current_run_id, input, items, preselect_index)) =
                receive_batch(&receiver)
            {
                if let Some(filtered_items) = Self::filter_items(
                    run_id.clone(),
                    current_run_id,
                    &input,
                    items,
                    &mut matcher,
                ) {
                    if let Err(err) = resp_tx.send((
                        current_run_id,
                        input,
                        filtered_items,
                        preselect_index,
                    )) {
                        tracing::error!("{:?}", err);
                    }
                }
            } else {
                return;
            }
        }
    }
}

impl KeyPressFocus for PaletteData {
    fn get_mode(&self) -> lapce_core::mode::Mode {
        Mode::Insert
    }

    fn check_condition(
        &self,
        condition: crate::keypress::condition::Condition,
    ) -> bool {
        matches!(
            condition,
            Condition::ListFocus | Condition::PaletteFocus | Condition::ModalFocus
        )
    }

    fn run_command(
        &self,
        command: &crate::command::LapceCommand,
        count: Option<usize>,
        mods: Modifiers,
    ) -> CommandExecuted {
        match &command.kind {
            CommandKind::Workbench(_) => {}
            CommandKind::Scroll(_) => {}
            CommandKind::Focus(cmd) => {
                self.run_focus_command(cmd);
            }
            CommandKind::Edit(_)
            | CommandKind::Move(_)
            | CommandKind::MultiSelection(_) => {
                self.input_editor.run_command(command, count, mods);
            }
            CommandKind::MotionMode(_) => {}
        }
        CommandExecuted::Yes
    }

    fn receive_char(&self, c: &str) {
        self.input_editor.receive_char(c);
    }
}


/// Merge saved run.toml configs with project-script and Xdebug preset
/// discovery for the workspace. A saved entry wins on name, then a project
/// script, then a preset. Xdebug presets are only produced for PHP
/// workspaces (xdebug_configs is empty otherwise).
fn merged_run_configs(
    saved: Option<Vec<lapce_rpc::dap_types::RunDebugConfig>>,
    root: Option<&std::path::Path>,
) -> Vec<lapce_rpc::dap_types::RunDebugConfig> {
    let mut all = saved.unwrap_or_default();
    if let Some(root) = root {
        for found in crate::project_scripts::discover(root) {
            if !all.iter().any(|c| c.name == found.name) {
                all.push(found);
            }
        }
        for preset in lapce_proxy::php_debug::xdebug_configs(root) {
            if !all.iter().any(|c| c.name == preset.name) {
                all.push(preset);
            }
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use lapce_rpc::dap_types::{ConfigSource, DapId, RunDebugConfig};

    fn saved_config(name: &str, program: &str) -> RunDebugConfig {
        RunDebugConfig {
            debug_options: Default::default(),
            ty: None,
            name: name.to_string(),
            program: program.to_string(),
            args: None,
            cwd: None,
            env: None,
            prelaunch: None,
            debug_command: None,
            dap_id: DapId::default(),
            tracing_output: false,
            config_source: ConfigSource::Palette,
        }
    }

    fn php_root(dir: &tempfile::TempDir) {
        std::fs::write(dir.path().join("index.php"), "<?php\n").unwrap();
    }

    #[test]
    fn xdebug_presets_appended_for_php_workspace() {
        let dir = tempfile::tempdir().unwrap();
        php_root(&dir);
        let merged = merged_run_configs(None, Some(dir.path()));
        assert!(merged.iter().any(|c| c.name == "Listen for Xdebug"));
        assert!(merged.iter().any(|c| c.name == "Debug current PHP file"));
    }

    #[test]
    fn saved_config_wins_over_xdebug_preset() {
        let dir = tempfile::tempdir().unwrap();
        php_root(&dir);
        let merged = merged_run_configs(
            Some(vec![saved_config("Listen for Xdebug", "php")]),
            Some(dir.path()),
        );
        let matches: Vec<_> = merged
            .iter()
            .filter(|c| c.name == "Listen for Xdebug")
            .collect();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].program, "php");
        assert!(matches[0].ty.is_none());
    }

    #[test]
    fn empty_program_listener_is_debug_only() {
        let dir = tempfile::tempdir().unwrap();
        php_root(&dir);
        let merged = merged_run_configs(None, Some(dir.path()));
        let listen = merged
            .iter()
            .find(|c| c.name == "Listen for Xdebug")
            .expect("listen preset");
        assert!(listen.program.trim().is_empty());
        assert!(listen.ty.is_some());
        let script = merged
            .iter()
            .find(|c| c.name == "Debug current PHP file")
            .expect("script preset");
        assert!(!script.program.trim().is_empty());
    }
}
