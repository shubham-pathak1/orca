//! Folder review state stays in the UI; persistence and scanning stay in services.
use crate::{protocol::Request, FolderChoice, FolderRuleDraft, OrcaWindow};
use orca_services::FolderNode;
use slint::{ComponentHandle, Model, VecModel};
use std::{path::Path, rc::Rc, sync::mpsc::Sender};

fn next_preview_revision(ui: &OrcaWindow) -> i32 {
    let revision = ui.dialogs().get_folder_preview_revision().wrapping_add(1);
    ui.dialogs().set_folder_preview_revision(revision);
    revision
}

pub(crate) fn drafts(state: &crate::DialogState) -> Vec<FolderRuleDraft> {
    let model = state.get_folder_rules();
    (0..model.row_count())
        .filter_map(|i| model.row_data(i))
        .collect()
}

pub(crate) fn choices(nodes: Vec<FolderNode>, rules: &[FolderRuleDraft]) -> Vec<FolderChoice> {
    nodes
        .into_iter()
        .map(|node| {
            let rule = rules
                .iter()
                .filter(|rule| Path::new(node.path.as_str()).starts_with(rule.path.as_str()))
                .max_by_key(|rule| rule.path.len());
            let mode = rules
                .iter()
                .find(|rule| rule.path == node.path)
                .map_or(node.explicit.as_str(), |rule| rule.mode.as_str());
            FolderChoice {
                path: node.path.into(),
                name: node.name.into(),
                mode: mode.into(),
                included: rule.map_or(node.included, |rule| rule.mode == "include"),
                has_children: node.has_children,
            }
        })
        .collect()
}

pub(crate) fn install(ui: &OrcaWindow, tx: Sender<Request>) {
    {
        let tx = tx.clone();
        let weak = ui.as_weak();
        ui.library().on_folder_action(move |action, folder| {
            let request = if action == "manage" {
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                Request::FolderPreview {
                    root: folder.to_string(),
                    current: folder.to_string(),
                    adding: false,
                    revision: next_preview_revision(&ui),
                }
            } else if action == "rescan" {
                Request::Folder(folder.into())
            } else {
                Request::Operation(
                    orca_services::operation_types::OperationRequest::RemoveSource {
                        key: folder.to_string(),
                    },
                )
            };
            let _ = tx.send(request);
        });
    }
    {
        let tx = tx.clone();
        let weak = ui.as_weak();
        ui.library().on_add_folder(move || {
            let tx = tx.clone();
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let revision = next_preview_revision(&ui);
            std::thread::spawn(move || {
                if let Some(path) = rfd::FileDialog::new().pick_folder() {
                    let root = path.to_string_lossy().into_owned();
                    let _ = tx.send(Request::FolderPreview {
                        current: root.clone(),
                        root,
                        adding: true,
                        revision,
                    });
                }
            });
        });
    }

    let weak = ui.as_weak();
    ui.dialogs().on_folder_tree(move |action, path, mode| {
        let Some(ui) = weak.upgrade() else {
            return;
        };

        let root = ui.dialogs().get_folder_root().to_string();
        let current = ui.dialogs().get_folder_current().to_string();
        let adding = ui.dialogs().get_folder_adding();
        match action.as_str() {
            "cancel" => {
                next_preview_revision(&ui);
                ui.dialogs().set_folder_dialog(false);
            }
            "finish" => {
                if adding {
                    let rules = drafts(&ui.dialogs())
                        .into_iter()
                        .map(|rule| (rule.path.to_string(), rule.mode.to_string()))
                        .collect();
                    let _ = tx.send(Request::AddFolder(root, rules));
                }
                next_preview_revision(&ui);
                ui.dialogs().set_folder_dialog(false);
            }
            "open" if Path::new(path.as_str()).starts_with(&root) && path != current => {
                let _ = tx.send(Request::FolderPreview {
                    root,
                    current: path.into(),
                    adding,
                    revision: next_preview_revision(&ui),
                });
            }
            "back" => {
                let parent = Path::new(&current).parent().unwrap_or(Path::new(&root));
                let parent = if parent.starts_with(&root) {
                    parent
                } else {
                    Path::new(&root)
                };
                let current = parent.to_string_lossy().into_owned();
                let _ = tx.send(Request::FolderPreview {
                    root,
                    current,
                    adding,
                    revision: next_preview_revision(&ui),
                });
            }
            "rule" if matches!(mode.as_str(), "include" | "exclude" | "inherit") => {
                if adding {
                    let mut rules = drafts(&ui.dialogs());
                    rules.retain(|rule| rule.path != path);
                    if mode != "inherit" {
                        rules.push(FolderRuleDraft {
                            path: path.clone(),
                            mode: mode.clone(),
                        });
                    }
                    ui.dialogs()
                        .set_folder_rules(Rc::new(VecModel::from(rules.clone())).into());
                    let model = ui.dialogs().get_folder_choices();
                    let mut rows = (0..model.row_count())
                        .filter_map(|i| model.row_data(i))
                        .collect::<Vec<_>>();
                    for row in &mut rows {
                        let rule = rules
                            .iter()
                            .filter(|rule| {
                                Path::new(row.path.as_str()).starts_with(rule.path.as_str())
                            })
                            .max_by_key(|rule| rule.path.len());
                        if row.path == path {
                            row.mode = mode.clone();
                        }
                        row.included = rule.is_none_or(|rule| rule.mode == "include");
                    }
                    ui.dialogs()
                        .set_folder_choices(Rc::new(VecModel::from(rows)).into());
                } else {
                    let _ = tx.send(Request::SetFolderRule {
                        root,
                        path: path.into(),
                        mode: mode.into(),
                        revision: ui.dialogs().get_folder_preview_revision(),
                    });
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_choices_inherit_parent_and_allow_nested_exceptions() {
        let rules = vec![
            FolderRuleDraft {
                path: "C:/Music/Skip".into(),
                mode: "exclude".into(),
            },
            FolderRuleDraft {
                path: "C:/Music/Skip/Keep".into(),
                mode: "include".into(),
            },
        ];
        let nodes = [
            "C:/Music/Skip/New",
            "C:/Music/Skip/Keep/New",
            "C:/Music/Skip-extra",
        ]
        .into_iter()
        .map(|path| FolderNode {
            path: path.into(),
            name: path.into(),
            explicit: "inherit".into(),
            included: true,
            has_children: false,
        })
        .collect();
        let rows = choices(nodes, &rules);
        assert!(!rows[0].included);
        assert!(rows[1].included);
        assert!(rows[2].included);
    }
}
