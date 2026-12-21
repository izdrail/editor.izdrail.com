use std::{rc::Rc, sync::Arc};

use floem::{
    View,
    event::EventListener,
    menu::{Menu, MenuItem},
    peniko::Color,
    reactive::{Memo, ReadSignal, RwSignal, SignalGet, SignalUpdate, SignalWith, create_memo},
    style::{AlignItems, CursorStyle, JustifyContent},
    views::{Decorators, container, drag_window_area, empty, label, stack, svg},
};
use lapce_rpc::proxy::ProxyStatus;

use crate::{
    app::{clickable_icon, not_clickable_icon, tooltip_label, window_menu},
    command::{LapceCommand, LapceWorkbenchCommand, WindowCommand},
    config::{LapceConfig, color::LapceColor, icon::LapceIcons},
    listener::Listener,
    main_split::MainSplitData,
    window_tab::WindowTabData,
    workspace::LapceWorkspace,
};

fn left(
    workspace: Arc<LapceWorkspace>,
    lapce_command: Listener<LapceCommand>,
    workbench_command: Listener<LapceWorkbenchCommand>,
    config: ReadSignal<Arc<LapceConfig>>,
    proxy_status: RwSignal<Option<ProxyStatus>>,
    num_window_tabs: Memo<usize>,
) -> impl View {
    let is_local = workspace.kind.is_local();
    let is_macos = cfg!(target_os = "macos");
    stack((
        empty().style(move |s| {
            let should_hide = if is_macos {
                num_window_tabs.get() > 1
            } else {
                true
            };
            s.width(75.0).apply_if(should_hide, |s| s.hide())
        }),
        container(svg(move || config.get().ui_svg(LapceIcons::LOGO)).style(
            move |s| {
                let config = config.get();
                s.size(16.0, 16.0)
                    .color(config.color(LapceColor::LAPCE_ICON_ACTIVE))
            },
        ))
        .style(move |s| s.margin_horiz(10.0).apply_if(is_macos, |s| s.hide())),
        not_clickable_icon(
            || LapceIcons::MENU,
            || false,
            || false,
            || "Menu",
            config,
        )
        .style(move |s| s.border(1.0).border_color(Color::TRANSPARENT).border_radius(6.0)
            .focus_visible(|s| s.border_color(config.get().color(LapceColor::EDITOR_FOCUS))))
        .popout_menu(move || window_menu(lapce_command, workbench_command))
        .style(move |s| {
            s.margin_left(4.0)
                .margin_right(6.0)
                .apply_if(is_macos, |s| s.hide())
        }),
        tooltip_label(
            config,
            container(svg(move || config.get().ui_svg(LapceIcons::REMOTE)).style(
                move |s| {
                    let config = config.get();
                    let size = (config.ui.icon_size() as f32 + 2.0).min(30.0);
                    s.size(size, size).color(if is_local {
                        config.color(LapceColor::LAPCE_ICON_ACTIVE)
                    } else {
                        match proxy_status.get() {
                            Some(_) => Color::WHITE,
                            None => config.color(LapceColor::LAPCE_ICON_ACTIVE),
                        }
                    })
                },
            )),
            || "Connect to Remote",
        )
        .style(move |s| s.border(1.0).border_color(Color::TRANSPARENT).border_radius(6.0)
            .focus_visible(|s| s.border_color(config.get().color(LapceColor::EDITOR_FOCUS))))
        .popout_menu(move || {
            #[allow(unused_mut)]
            let mut menu = Menu::new("").entry(
                MenuItem::new("Connect to SSH Host").action(move || {
                    workbench_command.send(LapceWorkbenchCommand::ConnectSshHost);
                }),
            );
            if !is_local
                && proxy_status.get().is_some_and(|p| {
                    matches!(p, ProxyStatus::Connecting | ProxyStatus::Connected)
                })
            {
                menu = menu.entry(MenuItem::new("Disconnect remote").action(
                    move || {
                        workbench_command
                            .send(LapceWorkbenchCommand::DisconnectRemote);
                    },
                ));
            }
            #[cfg(windows)]
            {
                menu = menu.entry(MenuItem::new("Connect to WSL Host").action(
                    move || {
                        workbench_command
                            .send(LapceWorkbenchCommand::ConnectWslHost);
                    },
                ));
            }
            menu
        })
        .style(move |s| {
            let config = config.get();
            let color = if is_local {
                Color::TRANSPARENT
            } else {
                match proxy_status.get() {
                    Some(ProxyStatus::Connected) => {
                        config.color(LapceColor::LAPCE_REMOTE_CONNECTED)
                    }
                    Some(ProxyStatus::Connecting) => {
                        config.color(LapceColor::LAPCE_REMOTE_CONNECTING)
                    }
                    Some(ProxyStatus::Disconnected) => {
                        config.color(LapceColor::LAPCE_REMOTE_DISCONNECTED)
                    }
                    None => Color::TRANSPARENT,
                }
            };
            s.height_pct(100.0)
                .padding_horiz(10.0)
                .items_center()
                .background(color)
                .hover(|s| {
                    s.cursor(CursorStyle::Pointer).background(
                        config.color(LapceColor::PANEL_HOVERED_BACKGROUND),
                    )
                })
                .active(|s| {
                    s.cursor(CursorStyle::Pointer).background(
                        config.color(LapceColor::PANEL_HOVERED_ACTIVE_BACKGROUND),
                    )
                })
        }),
        drag_window_area(empty())
            .style(|s| s.height_pct(100.0).flex_basis(0.0).flex_grow(1.0f32)),
    ))
    .style(move |s| {
        s.height_pct(100.0)
            .flex_basis(0.0)
            .flex_grow(1.0f32)
            .items_center()
    })
    .debug_name("Left Side of Top Bar")
}

fn middle(
    workspace: Arc<LapceWorkspace>,
    main_split: MainSplitData,
    workbench_command: Listener<LapceWorkbenchCommand>,
    config: ReadSignal<Arc<LapceConfig>>,
) -> impl View {
    let local_workspace = workspace.clone();
    let can_jump_backward = {
        let main_split = main_split.clone();
        create_memo(move |_| main_split.can_jump_location_backward(true))
    };
    let can_jump_forward =
        create_memo(move |_| main_split.can_jump_location_forward(true));

    let jump_backward = move || {
        clickable_icon(
            || LapceIcons::LOCATION_BACKWARD,
            move || {
                workbench_command.send(LapceWorkbenchCommand::JumpLocationBackward);
            },
            || false,
            move || !can_jump_backward.get(),
            || "Jump Backward",
            config,
        )
        .style(move |s| s.margin_horiz(6.0))
    };
    let jump_forward = move || {
        clickable_icon(
            || LapceIcons::LOCATION_FORWARD,
            move || {
                workbench_command.send(LapceWorkbenchCommand::JumpLocationForward);
            },
            || false,
            move || !can_jump_forward.get(),
            || "Jump Forward",
            config,
        )
        .style(move |s| s.margin_right(6.0))
    };

    let open_folder = move || {
        not_clickable_icon(
            || LapceIcons::PALETTE_MENU,
            || false,
            || false,
            || "Open Folder / Recent Workspace",
            config,
        )
        .style(move |s| s.border(1.0).border_color(Color::TRANSPARENT).border_radius(6.0)
            .focus_visible(|s| s.border_color(config.get().color(LapceColor::EDITOR_FOCUS))))
        .popout_menu(move || {
            Menu::new("")
                .entry(MenuItem::new("Open Folder").action(move || {
                    workbench_command.send(LapceWorkbenchCommand::OpenFolder);
                }))
                .entry(MenuItem::new("Open Recent Workspace").action(move || {
                    workbench_command.send(LapceWorkbenchCommand::PaletteWorkspace);
                }))
        })
    };

    stack((
        stack((
            drag_window_area(empty())
                .style(|s| s.height_pct(100.0).flex_basis(0.0).flex_grow(1.0f32)),
            jump_backward(),
            jump_forward(),
        ))
        .style(|s| {
            s.flex_basis(0)
                .flex_grow(1.0f32)
                .justify_content(Some(JustifyContent::FlexEnd))
        }),
        container(
            stack((
                svg(move || config.get().ui_svg(LapceIcons::SEARCH)).style(
                    move |s| {
                        let config = config.get();
                        let icon_size = config.ui.icon_size() as f32;
                        s.size(icon_size, icon_size)
                            .color(config.color(LapceColor::LAPCE_ICON_ACTIVE))
                    },
                ),
                label(move || {
                    if let Some(s) = local_workspace.display() {
                        s
                    } else {
                        "Open Folder".to_string()
                    }
                })
                .style(|s| s.padding_left(10).padding_right(5).selectable(false)),
                open_folder(),
            ))
            .style(|s| s.align_items(Some(AlignItems::Center))),
        )
        .keyboard_navigable()
        .on_event_stop(EventListener::PointerDown, |_| {})
        .on_click_stop(move |_| {
            if workspace.clone().path.is_some() {
                workbench_command.send(LapceWorkbenchCommand::PaletteHelpAndFile);
            } else {
                workbench_command.send(LapceWorkbenchCommand::PaletteWorkspace);
            }
        })
        .style(move |s| {
            let config = config.get();
            s.flex_basis(0)
                .flex_grow(10.0f32)
                .min_width(200.0)
                .max_width(500.0)
                .height(26.0)
                .justify_content(Some(JustifyContent::Center))
                .align_items(Some(AlignItems::Center))
                .border(1.0)
                .border_color(config.color(LapceColor::LAPCE_BORDER))
                .border_radius(6.0)
                .focus_visible(|s| s.border_color(config.color(LapceColor::EDITOR_FOCUS)))
                .background(config.color(LapceColor::EDITOR_BACKGROUND))
        }),
        stack((
            clickable_icon(
                || LapceIcons::START,
                move || {
                    workbench_command.send(LapceWorkbenchCommand::PaletteRunAndDebug)
                },
                || false,
                || false,
                || "Run and Debug",
                config,
            )
            .style(move |s| s.margin_horiz(6.0)),
            drag_window_area(empty())
                .style(|s| s.height_pct(100.0).flex_basis(0.0).flex_grow(1.0f32)),
        ))
        .style(move |s| {
            s.flex_basis(0)
                .flex_grow(1.0f32)
                .justify_content(Some(JustifyContent::FlexStart))
        }),
    ))
    .style(|s| {
        s.flex_basis(0)
            .flex_grow(2.0f32)
            .align_items(Some(AlignItems::Center))
            .justify_content(Some(JustifyContent::Center))
    })
    .debug_name("Middle of Top Bar")
}

fn right(
    window_command: Listener<WindowCommand>,
    workbench_command: Listener<LapceWorkbenchCommand>,
    num_window_tabs: Memo<usize>,
    window_maximized: RwSignal<bool>,
    config: ReadSignal<Arc<LapceConfig>>,
) -> impl View {
    stack((
        drag_window_area(empty())
            .style(|s| s.height_pct(100.0).flex_basis(0.0).flex_grow(1.0f32)),
        stack((not_clickable_icon(
            || LapceIcons::SETTINGS,
            || false,
            || false,
            || "Settings",
            config,
        )
        .style(move |s| s.border(1.0).border_color(Color::TRANSPARENT).border_radius(6.0)
            .focus_visible(|s| s.border_color(config.get().color(LapceColor::EDITOR_FOCUS))))
        .popout_menu(move || {
            Menu::new("")
                .entry(MenuItem::new("Command Palette").action(move || {
                    workbench_command.send(LapceWorkbenchCommand::PaletteCommand)
                }))
                .separator()
                .entry(workspace_toggle("Show Menubar", "ui", "show-menu-bar", config.get_untracked().ui.show_menu_bar))
                .entry(workspace_toggle("Show Toolbar", "ui", "show-toolbar", config.get_untracked().ui.show_toolbar))
                .entry(workspace_toggle("Show Statusbar", "ui", "show-status-bar", config.get_untracked().ui.show_status_bar))
                .separator()
                .entry(MenuItem::new("Open Settings").action(move || {
                    workbench_command.send(LapceWorkbenchCommand::OpenSettings)
                }))
                .entry(MenuItem::new("Open Keyboard Shortcuts").action(move || {
                    workbench_command
                        .send(LapceWorkbenchCommand::OpenKeyboardShortcuts)
                }))
                .entry(MenuItem::new("Open Theme Color Settings").action(
                    move || {
                        workbench_command
                            .send(LapceWorkbenchCommand::OpenThemeColorSettings)
                    },
                ))
                .separator()
                .entry(MenuItem::new("About Gravity Editor").action(move || {
                    workbench_command.send(LapceWorkbenchCommand::ShowAbout)
                }))
        }),))
        .style(move |s| s.margin_horiz(6.0)),
        window_controls_view(
            window_command,
            true,
            num_window_tabs,
            window_maximized,
            config,
        ),
    ))
    .style(|s| {
        s.flex_basis(0)
            .flex_grow(1.0f32)
            .justify_content(Some(JustifyContent::FlexEnd))
    })
    .debug_name("Right of top bar")
}

pub fn title(window_tab_data: Rc<WindowTabData>) -> impl View {
    let workspace = window_tab_data.workspace.clone();
    let lapce_command = window_tab_data.common.lapce_command;
    let workbench_command = window_tab_data.common.workbench_command;
    let window_command = window_tab_data.common.window_common.window_command;
    let proxy_status = window_tab_data.common.proxy_status;
    let num_window_tabs = window_tab_data.common.window_common.num_window_tabs;
    let window_maximized = window_tab_data.common.window_common.window_maximized;
    let config = window_tab_data.common.config;
    stack((
        left(
            workspace.clone(),
            lapce_command,
            workbench_command,
            config,
            proxy_status,
            num_window_tabs,
        ),
        middle(
            workspace,
            window_tab_data.main_split.clone(),
            workbench_command,
            config,
        ),
        right(
            window_command,
            workbench_command,
            num_window_tabs,
            window_maximized,
            config,
        ),
    ))
    .style(move |s| {
        let config = config.get();
        s.width_pct(100.0)
            .height(37.0)
            .items_center()
            .background(config.color(LapceColor::PANEL_BACKGROUND))
            .border_bottom(1.0)
            .border_color(config.color(LapceColor::LAPCE_BORDER))
    })
    .debug_name("Title / Top Bar")
}

/// Keep the native title controls above the workspace chrome. Both compact
/// rows count towards title_height so overlays and panel sizing still align.
pub fn reference_panel_tabs(window_tab_data: Rc<WindowTabData>) -> impl View {
    use LapceWorkbenchCommand as W;
    let config = window_tab_data.common.config;
    let command = window_tab_data.common.workbench_command;
    let tab = |name, kind: crate::panel::kind::PanelKind| {
        let data = window_tab_data.clone();
        let panel = data.panel.clone();
        chrome_control(name, Some(kind.svg_name()), config)
            .on_click_stop(move |_| data.toggle_panel_visual(kind))
            .style(move |s| s.apply_if(panel.is_panel_visible_tracked(kind), |s|
                s.background(config.get().color(LapceColor::PANEL_CURRENT_BACKGROUND))))
    };
    use crate::panel::kind::PanelKind as P;
    stack((
        chrome_control("Output", Some(LapceIcons::FILE), config)
            .on_click_stop(move |_| command.send(W::OpenLogFile)),
        tab("Diagnostics", P::Problem), tab("Search", P::Search),
        tab("Project", P::FileExplorer), tab("Terminal", P::Terminal),
        {
            let data = window_tab_data.clone();
            chrome_control("More", Some(LapceIcons::ELLIPSIS), config).popout_menu(move || {
                let item = |name, kind| {
                    let d = data.clone();
                    MenuItem::new(name).action(move || d.toggle_panel_visual(kind))
                };
                Menu::new("More Panels").compact()
                    .entry(item("Call Hierarchy", P::CallHierarchy))
                    .entry(item("References", P::References))
                    .entry(item("Implementations", P::Implementation))
            })
        },
    )).style(move |s| s.height_full().items_center().flex_shrink(0.0)
        .apply_if(!config.get().ui.reference_workspace, |s| s.hide()))
}

pub fn workspace_chrome(window_tab_data: Rc<WindowTabData>) -> impl View {
    use lapce_core::command::{EditCommand, FocusCommand};
    use crate::{command::CommandKind, doc::DocContent};
    use LapceWorkbenchCommand as W;

    let config = window_tab_data.common.config;
    let workbench = window_tab_data.common.workbench_command;
    let editor_command = window_tab_data.common.lapce_command;
    let active_editor = window_tab_data.main_split.active_editor;
    let work = move |name, command: W| {
        MenuItem::new(name).action(move || workbench.send(command.clone()))
    };
    let edit = move |name, command: CommandKind| {
        MenuItem::new(name).action(move || {
            editor_command.send(LapceCommand { kind: command.clone(), data: None });
        })
    };
    let open_menu = move || {
        Menu::new("Open").compact()
            .entry(work("Open File…", W::OpenFile))
            .entry(work("Open Folder…", W::OpenFolder))
            .entry(work("Open Recent Workspace…", W::PaletteWorkspace))
    };
    let menus = stack((
        chrome_control("File", None, config).popout_menu(move || {
            Menu::new("File").compact()
                .entry(work("New File", W::NewFile))
                .entry(open_menu())
                .entry(work("Find File by Name…", W::Palette))
                .entry(edit("Save", CommandKind::Focus(FocusCommand::Save)))
                .entry(work("Save All", W::SaveAll))
                .separator()
                .entry(work("Close Folder", W::CloseFolder))
        }),
        chrome_control("Edit", None, config).popout_menu(move || {
            Menu::new("Edit").compact()
                .entry(edit("Undo", CommandKind::Edit(EditCommand::Undo)))
                .entry(edit("Redo", CommandKind::Edit(EditCommand::Redo)))
                .separator()
                .entry(edit("Cut", CommandKind::Edit(EditCommand::ClipboardCut)))
                .entry(edit("Copy", CommandKind::Edit(EditCommand::ClipboardCopy)))
                .entry(edit("Paste", CommandKind::Edit(EditCommand::ClipboardPaste)))
                .entry(edit("Find", CommandKind::Focus(FocusCommand::Search)))
                .entry(work("Search in Project…", W::ToggleSearchFocus))
        }),
        chrome_control("Selection", None, config).popout_menu(move || {
            Menu::new("Selection").compact()
                .entry(edit("Cut", CommandKind::Edit(EditCommand::ClipboardCut)))
                .entry(edit("Copy", CommandKind::Edit(EditCommand::ClipboardCopy)))
        }),
        chrome_control("View", None, config).popout_menu(move || {
            Menu::new("View").compact()
                .entry(work("Toggle File Explorer", W::ToggleFileExplorerVisual))
                .entry(work("Toggle AI Chat", W::ToggleAiChat))
                .entry(work("Toggle Terminal", W::ToggleTerminalVisual))
                .entry(work("Toggle Problems", W::ToggleProblemVisual))
        }),
        chrome_control("Go", None, config).popout_menu(move || {
            Menu::new("Go").compact()
                .entry(work("Go to File…", W::Palette))
                .entry(work("Go to Line…", W::PaletteLine))
                .entry(work("Go to Symbol…", W::PaletteSymbol))
                .entry(edit("Go to Definition", CommandKind::Focus(FocusCommand::GotoDefinition)))
        }),
        chrome_control("Projects", None, config).popout_menu(move || {
            Menu::new("Projects").compact()
                .entry(work("Open Folder…", W::OpenFolder))
                .entry(work("Recent Projects…", W::PaletteWorkspace))
                .entry(work("Close Folder", W::CloseFolder))
        }).style(move |s| s.apply_if(!config.get().ui.reference_workspace, |s| s.hide())),
        chrome_control("LSP Client", None, config).popout_menu(move || {
            Menu::new("LSP Client").compact()
                .entry(work("Diagnostics", W::ToggleProblemVisual))
                .entry(work("Project Diagnostics Document", W::OpenProjectDiagnostics))
                .entry(edit("Go to Definition", CommandKind::Focus(FocusCommand::GotoDefinition)))
        }).style(move |s| s.apply_if(!config.get().ui.reference_workspace, |s| s.hide())),
        chrome_control("Sessions", None, config).popout_menu(move || {
            Menu::new("Sessions").compact()
                .entry(work("New Window…", W::NewWindow))
                .entry(work("Next Workspace Tab", W::NextWindowTab))
                .entry(work("Previous Workspace Tab", W::PreviousWindowTab))
                .entry(work("Open Recent Workspace…", W::PaletteWorkspace))
        }).style(move |s| s.apply_if(!config.get().ui.reference_workspace, |s| s.hide())),
        chrome_control("Tools", None, config).popout_menu(move || {
            Menu::new("Tools").compact().entry(work("Command Palette…", W::PaletteCommand))
        }),
        chrome_control("Settings", None, config).popout_menu(move || {
            let c = config.get_untracked();
            Menu::new("Settings")
                .compact()
                .entry(work("Window Color Scheme…", W::ChangeColorTheme))
                .separator()
                .entry(workspace_toggle("Show Menubar", "ui", "show-menu-bar", c.ui.show_menu_bar))
                .entry(workspace_toggle("Show Toolbar", "ui", "show-toolbar", c.ui.show_toolbar))
                .entry(workspace_toggle("Show Statusbar", "ui", "show-status-bar", c.ui.show_status_bar))
                .entry(workspace_toggle("Show Navigation Bar", "editor", "show-bread-crumbs", c.editor.show_bread_crumbs))
                .separator()
                .entry(workspace_toggle("Reference Workspace Layout", "ui", "reference-workspace", c.ui.reference_workspace))
                .entry(work("Configure Keyboard Shortcuts…", W::OpenKeyboardShortcuts))
                .entry(work("Configure Gravity Editor…", W::OpenSettings))
        }),
        chrome_control("Help", None, config).popout_menu(move || {
            Menu::new("Help").compact().entry(work("About Gravity Editor", W::ShowAbout))
        }),
    ));
    let available = move |kind: &CommandKind| {
        active_editor.get().is_some_and(|editor| {
            let doc = editor.doc_signal().get();
            if doc.content.get().read_only() {
                return false;
            }
            match kind {
                CommandKind::Edit(EditCommand::Undo) => doc.projection.get().is_some() || doc.buffer.with(|buffer| buffer.can_undo()),
                CommandKind::Edit(EditCommand::Redo) => doc.projection.get().is_some() || doc.buffer.with(|buffer| buffer.can_redo()),
                _ => true,
            }
        })
    };
    // The current picker only saves untitled buffers to a new path. Never
    // offer it for regular files until the copy/rename flow supports those.
    let can_save_as = move || {
        active_editor.get().is_some_and(|editor| {
            let doc = editor.doc_signal().get();
            matches!(doc.content.get(), DocContent::Scratch { read_only: false, .. })
                && doc.projection.get().is_none()
        })
    };
    let save_as_split = window_tab_data.main_split.clone();
    let toolbar_button = move |name, icon, kind: CommandKind| {
        let disabled_kind = kind.clone();
        chrome_control(name, icon, config)
            .disabled(move || !available(&disabled_kind))
            .on_click_stop(move |_| {
                if available(&kind) {
                    editor_command.send(LapceCommand { kind: kind.clone(), data: None });
                }
            })
    };
    let toolbar = stack((
        chrome_control("New", Some(LapceIcons::ADD), config).on_click_stop(move |_| {
            workbench.send(W::NewFile);
        }),
        chrome_control("Open ▾", Some(LapceIcons::DIRECTORY_OPENED), config).popout_menu(open_menu),
        chrome_control("Find File", Some(LapceIcons::SEARCH), config)
            .on_click_stop(move |_| workbench.send(W::Palette))
            .style(move |s| s.apply_if(!config.get().ui.reference_workspace, |s| s.hide())),
        toolbar_button("Save", Some(LapceIcons::FILE), CommandKind::Focus(FocusCommand::Save)),
        chrome_control("Save As", Some(LapceIcons::FILE), config)
            .disabled(move || !can_save_as())
            .on_click_stop(move |_| {
                if can_save_as() {
                    if let Some(editor) = active_editor.get_untracked() {
                        save_as_split.save_scratch_doc(editor.doc());
                    }
                }
            }),
        toolbar_button("Undo", Some(LapceIcons::LOCATION_BACKWARD), CommandKind::Edit(EditCommand::Undo)),
        toolbar_button("Redo", Some(LapceIcons::LOCATION_FORWARD), CommandKind::Edit(EditCommand::Redo)),
    ));
    let row_style = move |s: floem::style::Style| {
        let config = config.get();
        s.width_full().min_width(0.0).items_center().padding_horiz(5.0)
            .padding_vert(2.0).border_bottom(1.0)
            .border_color(config.color(LapceColor::LAPCE_BORDER))
            .background(config.color(LapceColor::PANEL_BACKGROUND))
    };
    let title_height = window_tab_data.title_height;
    stack((
        title(window_tab_data),
        menus.style(row_style).style(move |s| s.apply_if(!config.get().ui.show_menu_bar, |s| s.hide())),
        toolbar.style(row_style).style(move |s| s.apply_if(!config.get().ui.show_toolbar, |s| s.hide())),
    ))
    .on_resize(move |rect| {
        if rect.height() != title_height.get_untracked() {
            title_height.set(rect.height());
        }
    })
    .style(|s| s.width_full().flex_col().flex_shrink(0.0))
}

fn workspace_toggle(label: &str, section: &'static str, key: &'static str, shown: bool) -> MenuItem {
    let tick = if shown { '☑' } else { '☐' };
    MenuItem::new(format!("{tick}  {label}")).action(move || {
        if LapceConfig::update_file(section, key, toml_edit::Value::from(!shown)).is_none() {
            tracing::warn!(section = section, key = key, "Could not save workspace visibility setting");
        }
    })
}

fn chrome_control(
    text: &'static str,
    icon: Option<&'static str>,
    config: ReadSignal<Arc<LapceConfig>>,
) -> impl View {
    stack((
        svg(move || icon.map(|icon| config.get().ui_svg(icon)).unwrap_or_default())
            .style(move |s| s.size(14.0, 14.0).margin_right(4.0).apply_if(icon.is_none(), |s| s.hide())),
        label(move || text).style(|s| s.selectable(false)),
    ))
    .keyboard_navigable()
    .style(move |s| {
        let c = config.get();
        s.padding_horiz(8.0).items_center().min_height(22.0)
            .font_size(c.ui.font_size() as f32)
            .border(1.0).border_color(Color::TRANSPARENT).border_radius(4.0)
            .color(c.color(LapceColor::PANEL_FOREGROUND))
            .hover(|s| s.cursor(CursorStyle::Pointer).background(c.color(LapceColor::PANEL_HOVERED_BACKGROUND)))
            .focus_visible(|s| s.border_color(c.color(LapceColor::EDITOR_FOCUS)))
            .disabled(|s| s.cursor(CursorStyle::Default).color(c.color(LapceColor::LAPCE_ICON_INACTIVE)))
    })
}

pub fn window_controls_view(
    window_command: Listener<WindowCommand>,
    is_title: bool,
    num_window_tabs: Memo<usize>,
    window_maximized: RwSignal<bool>,
    config: ReadSignal<Arc<LapceConfig>>,
) -> impl View {
    stack((
        clickable_icon(
            || LapceIcons::WINDOW_MINIMIZE,
            || {
                floem::action::minimize_window();
            },
            || false,
            || false,
            || "Minimize",
            config,
        )
        .style(|s| s.margin_right(16.0).margin_left(10.0)),
        clickable_icon(
            move || {
                if window_maximized.get() {
                    LapceIcons::WINDOW_RESTORE
                } else {
                    LapceIcons::WINDOW_MAXIMIZE
                }
            },
            move || {
                floem::action::set_window_maximized(
                    !window_maximized.get_untracked(),
                );
            },
            || false,
            || false,
            || "Maximize",
            config,
        )
        .style(|s| s.margin_right(16.0)),
        clickable_icon(
            || LapceIcons::WINDOW_CLOSE,
            move || {
                window_command.send(WindowCommand::CloseWindow);
            },
            || false,
            || false,
            || "Close Window",
            config,
        )
        .style(|s| s.margin_right(6.0)),
    ))
    .style(move |s| {
        s.apply_if(
            cfg!(target_os = "macos")
                || !config.get_untracked().core.custom_titlebar
                || (is_title && num_window_tabs.get() > 1),
            |s| s.hide(),
        )
    })
}
