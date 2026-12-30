use services::clipboard::{ClipboardContent, DbStamp, cliphist_db_stamp};
use services::{ClipboardItem, ClipboardService, Snippet};
use std::collections::HashMap;
use std::sync::Arc;

const THUMB_BATCH_SIZE: usize = 4;
const MAX_CACHED_IMAGES: usize = 128;

pub(super) enum Request {
    Active(bool),
    Refresh { force: bool },
    HydrateThumbs,
    Copy(ClipboardItem),
    CopyText(String),
    Pin(ClipboardItem),
    RemoveHistory(String),
    RemoveSnippet(String),
    Clear,
}

pub(super) struct CopiedPayload {
    pub content: ClipboardContent,
    pub copied_via_wl_copy: bool,
}

pub(super) struct Reply {
    pub items: Option<Vec<ClipboardItem>>,
    pub snippets: Option<Vec<Snippet>>,
    pub images: Option<HashMap<String, Arc<gpui::Image>>>,
    pub pinned: Option<Vec<String>>,
    pub copied: Option<CopiedPayload>,
    pub error: Option<String>,
    pub finished: bool,
}

pub(super) fn start(
    service: ClipboardService,
    initial_stamp: Option<DbStamp>,
    initial_items: Vec<ClipboardItem>,
    initial_images: HashMap<String, Arc<gpui::Image>>,
) -> (
    tokio::sync::mpsc::UnboundedSender<Request>,
    tokio::sync::mpsc::UnboundedReceiver<Reply>,
    tokio::task::JoinHandle<()>,
) {
    let (sender, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (results, receiver) = tokio::sync::mpsc::unbounded_channel();
    let worker_sender = sender.clone();
    let worker = services::spawn_tokio(async move {
        let mut active = false;
        let mut last_stamp = initial_stamp;
        let mut items = initial_items;
        let mut decoded = HashMap::<String, String>::new();
        let mut images = initial_images;
        let mut refresh = tokio::time::interval(std::time::Duration::from_secs(2));
        refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Skip the immediate first tick since ClipboardApplet sends an initial Refresh.
        refresh.tick().await;

        loop {
            let request = tokio::select! {
                biased;
                request = requests.recv() => {
                    let Some(request) = request else { break; };
                    request
                }
                _ = refresh.tick(), if active => Request::Refresh { force: false },
            };

            match request {
                Request::Active(value) => {
                    active = value;
                    continue;
                }
                Request::Copy(item) => {
                    let svc = service.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        let content = svc.read_item(&item)?;
                        let copied_via_wl_copy = match &content {
                            ClipboardContent::Text(text) => svc.copy_text(text),
                            ClipboardContent::Image(bytes) => svc.copy_binary(bytes, "image/png"),
                        };
                        if copied_via_wl_copy || matches!(content, ClipboardContent::Text(_)) {
                            Ok((content, copied_via_wl_copy))
                        } else {
                            Err("Could not copy this item".to_string())
                        }
                    })
                    .await;

                    let reply = match result {
                        Ok(Ok((content, copied_via_wl_copy))) => Reply {
                            items: None,
                            snippets: None,
                            images: None,
                            pinned: None,
                            copied: Some(CopiedPayload {
                                content,
                                copied_via_wl_copy,
                            }),
                            error: None,
                            finished: true,
                        },
                        Ok(Err(err)) => Reply {
                            items: None,
                            snippets: None,
                            images: None,
                            pinned: None,
                            copied: None,
                            error: Some(err),
                            finished: true,
                        },
                        Err(_) => Reply {
                            items: None,
                            snippets: None,
                            images: None,
                            pinned: None,
                            copied: None,
                            error: Some("Could not copy this item".to_string()),
                            finished: true,
                        },
                    };
                    if results.send(reply).is_err() {
                        break;
                    }
                    continue;
                }
                Request::CopyText(text) => {
                    let svc = service.clone();
                    let text_clone = text.clone();
                    let copied_via_wl_copy =
                        tokio::task::spawn_blocking(move || svc.copy_text(&text_clone))
                            .await
                            .unwrap_or(false);
                    let reply = Reply {
                        items: None,
                        snippets: None,
                        images: None,
                        pinned: None,
                        copied: Some(CopiedPayload {
                            content: ClipboardContent::Text(text),
                            copied_via_wl_copy,
                        }),
                        error: None,
                        finished: true,
                    };
                    if results.send(reply).is_err() {
                        break;
                    }
                    continue;
                }
                Request::Refresh { force } => {
                    let current_stamp = cliphist_db_stamp();
                    if !force
                        && !items.is_empty()
                        && current_stamp.is_some()
                        && current_stamp == last_stamp
                    {
                        if has_unloaded_thumbnails(&items, &images) {
                            let items_clone = items.clone();
                            let mut next_images = images.clone();
                            let loaded = tokio::task::spawn_blocking(move || {
                                for item in items_clone.iter().take(MAX_CACHED_IMAGES) {
                                    if item.is_image
                                        && let Some(path) = &item.image_path
                                    {
                                        load_image_into_cache(&mut next_images, &item.id, path);
                                    }
                                }
                                next_images
                            })
                            .await;
                            if let Ok(updated_images) = loaded {
                                images = updated_images;
                                let _ = results.send(Reply {
                                    items: None,
                                    snippets: None,
                                    images: Some(images.clone()),
                                    pinned: None,
                                    copied: None,
                                    error: None,
                                    finished: false,
                                });
                            }
                        }
                        if has_missing_thumbnails(&items) {
                            let _ = worker_sender.send(Request::HydrateThumbs);
                        }
                        continue;
                    }

                    let svc = service.clone();
                    let state = decoded.clone();
                    let cached_images = images.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        build_refresh_reply(&svc, state, cached_images, None, false)
                    })
                    .await;

                    match result {
                        Ok((reply, next_items, next_state, next_images, next_stamp)) => {
                            items = next_items;
                            decoded = next_state;
                            images = next_images;
                            last_stamp = next_stamp;
                            let needs_thumbs = has_missing_thumbnails(&items);
                            if results.send(reply).is_err() {
                                break;
                            }
                            if needs_thumbs {
                                let _ = worker_sender.send(Request::HydrateThumbs);
                            }
                        }
                        Err(_) => {
                            let _ = results.send(error_reply("Could not update clipboard history"));
                        }
                    }
                    continue;
                }
                Request::HydrateThumbs => {
                    let pending: Vec<ClipboardItem> = items
                        .iter()
                        .filter(|item| item.is_image && item.image_path.is_none())
                        .take(THUMB_BATCH_SIZE)
                        .cloned()
                        .collect();
                    if pending.is_empty() {
                        continue;
                    }

                    let svc = service.clone();
                    let mut next_items = items.clone();
                    let mut next_images = images.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        let mut changed = false;
                        for item in pending {
                            if let Some(path) = svc.ensure_thumbnail(&item) {
                                if let Some(slot) =
                                    next_items.iter_mut().find(|it| it.id == item.id)
                                {
                                    slot.image_path = Some(path.clone());
                                    changed = true;
                                }
                                load_image_into_cache(&mut next_images, &item.id, &path);
                            }
                        }
                        (changed, next_items, next_images)
                    })
                    .await;

                    if let Ok((changed, updated_items, updated_images)) = result {
                        items = updated_items;
                        images = updated_images;
                        if changed {
                            let reply = Reply {
                                items: Some(items.clone()),
                                snippets: None,
                                images: Some(images.clone()),
                                pinned: None,
                                copied: None,
                                error: None,
                                finished: false,
                            };
                            if results.send(reply).is_err() {
                                break;
                            }
                        }
                        if has_missing_thumbnails(&items) {
                            let _ = worker_sender.send(Request::HydrateThumbs);
                        }
                    }
                    continue;
                }
                other => {
                    let svc = service.clone();
                    let state = decoded.clone();
                    let cached_images = images.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        process_mutation(&svc, other, state, cached_images)
                    })
                    .await;

                    match result {
                        Ok((reply, next_items, next_state, next_images, next_stamp)) => {
                            items = next_items;
                            decoded = next_state;
                            images = next_images;
                            last_stamp = next_stamp;
                            if results.send(reply).is_err() {
                                break;
                            }
                        }
                        Err(_) => {
                            let _ = results.send(error_reply("Could not update clipboard history"));
                        }
                    }
                }
            }
        }
    });
    (sender, receiver, worker)
}

fn has_missing_thumbnails(items: &[ClipboardItem]) -> bool {
    items
        .iter()
        .take(MAX_CACHED_IMAGES)
        .any(|item| item.is_image && item.image_path.is_none())
}

fn has_unloaded_thumbnails(
    items: &[ClipboardItem],
    images: &HashMap<String, Arc<gpui::Image>>,
) -> bool {
    images.len() < MAX_CACHED_IMAGES
        && items
            .iter()
            .take(MAX_CACHED_IMAGES)
            .any(|item| item.is_image && item.image_path.is_some() && !images.contains_key(&item.id))
}

fn load_image_into_cache(
    images: &mut HashMap<String, Arc<gpui::Image>>,
    id: &str,
    path: &std::path::Path,
) {
    if images.contains_key(id) || images.len() >= MAX_CACHED_IMAGES {
        return;
    }
    if let Ok(bytes) = std::fs::read(path) {
        images.insert(
            id.to_string(),
            Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes)),
        );
    }
}

fn compute_pinned(
    items: &[ClipboardItem],
    snippets: &[Snippet],
    decoded: &HashMap<String, String>,
) -> Vec<String> {
    if snippets.is_empty() {
        return Vec::new();
    }
    items
        .iter()
        .filter(|item| {
            !item.is_image
                && snippets.iter().any(|snippet| {
                    snippet.content == *decoded.get(&item.id).unwrap_or(&item.preview)
                })
        })
        .map(|item| item.id.clone())
        .collect()
}

fn build_refresh_reply(
    service: &ClipboardService,
    mut decoded: HashMap<String, String>,
    mut images: HashMap<String, Arc<gpui::Image>>,
    error: Option<String>,
    finished: bool,
) -> (
    Reply,
    Vec<ClipboardItem>,
    HashMap<String, String>,
    HashMap<String, Arc<gpui::Image>>,
    Option<DbStamp>,
) {
    let stamp = cliphist_db_stamp();
    let items = service.fetch_history_fast();
    let snippets = service.get_snippets();
    decoded.retain(|id, _| items.iter().any(|item| &item.id == id));
    images.retain(|id, _| items.iter().any(|item| &item.id == id));

    for item in items.iter().take(MAX_CACHED_IMAGES) {
        if item.is_image
            && let Some(path) = &item.image_path
        {
            load_image_into_cache(&mut images, &item.id, path);
        }
    }

    let pinned = compute_pinned(&items, &snippets, &decoded);
    let reply = Reply {
        items: Some(items.clone()),
        snippets: Some(snippets),
        images: Some(images.clone()),
        pinned: Some(pinned),
        copied: None,
        error,
        finished,
    };
    (reply, items, decoded, images, stamp)
}

fn process_mutation(
    service: &ClipboardService,
    request: Request,
    mut decoded: HashMap<String, String>,
    mut images: HashMap<String, Arc<gpui::Image>>,
) -> (
    Reply,
    Vec<ClipboardItem>,
    HashMap<String, String>,
    HashMap<String, Arc<gpui::Image>>,
    Option<DbStamp>,
) {
    let operation = match request {
        Request::Pin(item) => service.read_item(&item).and_then(|content| {
            let ClipboardContent::Text(text) = content else {
                return Err("Could not update clipboard history".into());
            };
            decoded.insert(item.id, text.clone());
            if let Some(snippet) = service
                .get_snippets()
                .iter()
                .find(|snippet| snippet.content == text)
            {
                if service.remove_snippet(&snippet.id) {
                    Ok(())
                } else {
                    Err("Could not update clipboard history".into())
                }
            } else {
                let title: String = text.lines().next().unwrap_or("").chars().take(32).collect();
                if service.add_snippet(&title, &text).is_some() {
                    Ok(())
                } else {
                    Err("Could not update clipboard history".into())
                }
            }
        }),
        Request::RemoveHistory(id) => {
            if service.delete_history_item(&id) {
                decoded.remove(&id);
                images.remove(&id);
                Ok(())
            } else {
                Err("Could not remove history item".into())
            }
        }
        Request::RemoveSnippet(id) => {
            if service.remove_snippet(&id) {
                Ok(())
            } else {
                Err("Could not update clipboard history".into())
            }
        }
        Request::Clear => {
            if service.clear_history() {
                decoded.clear();
                images.clear();
                Ok(())
            } else {
                Err("Could not update clipboard history".into())
            }
        }
        Request::Active(_)
        | Request::Refresh { .. }
        | Request::HydrateThumbs
        | Request::Copy(_)
        | Request::CopyText(_) => Ok(()),
    };

    build_refresh_reply(service, decoded, images, operation.err(), true)
}

fn error_reply(message: &str) -> Reply {
    Reply {
        items: None,
        snippets: None,
        images: None,
        pinned: None,
        copied: None,
        error: Some(message.into()),
        finished: true,
    }
}
