//! Resolve the current tab again before presenting or accepting a proposal.
use super::*;
use crate::backend::assist::{Lookup, Row, RowKind};
use crate::proto::services::v1::ObjectKind;
use crate::sql_editor::completion::{self, Batch, Candidate, CandidateKind};
use futures_util::{
    FutureExt,
    future::{LocalBoxFuture, Shared},
};
use sqarvo_sql_analysis::{Completion, LocalTerms, Profile, Scope};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    tab: String,
    profile: String,
    session: Option<String>,
    browse_metadata: bool,
    generation: u64,
    db_revision: u64,
    catalog: String,
    driver: Option<String>,
    epoch: u64,
    schema_epoch: u64,
}
fn identity(set: &TabSet, id: &str) -> Option<Identity> {
    use crate::backend::database_scope::{DRIVER_ID, SQL_SERVER};

    let tab = set.current()?;
    if tab.id != id
        || tab.close_phase.get() != ClosePhase::Idle
        || tab.binding.pending.borrow().is_some()
        || tab.catalog.switching.get()
    {
        return None;
    }
    let sql = tab.sql.as_ref()?;
    let driver = tab.session().and_then(|_| tab.driver());
    let local_only = match driver.as_deref() {
        Some(SQL_SERVER) => !tab.catalog.saved_query_verified.get(),
        Some(DRIVER_ID) => sql.transaction_gate().is_some(),
        _ => false,
    };
    let session = if local_only { None } else { tab.session() };
    Some(Identity {
        tab: id.into(),
        profile: tab.binding.bound(),
        session,
        browse_metadata: false,
        generation: tab.binding.generation.get(),
        db_revision: tab.catalog.revision.get(),
        catalog: tab.catalog.truth().unwrap_or_default(),
        driver,
        epoch: set.assist_epoch.get(),
        schema_epoch: sql.completion_schema_epoch(),
    })
}
type Fetch = Shared<LocalBoxFuture<'static, Option<Result<crate::backend::assist::Rows, String>>>>;
struct Cache {
    key: (Identity, Lookup),
    at: Instant,
    fetch: Fetch,
}
fn local_candidates(analysis: &Completion, profile: Profile) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    let prefix = analysis.prefix.to_ascii_uppercase();
    let mut offer = |name: &str, kind, detail: &str| {
        if name.starts_with(&prefix) {
            candidates.push(Candidate {
                name: name.into(),
                text: name.into(),
                kind,
                detail: detail.into(),
            });
        }
    };
    let keyword = crate::l10n::t("tabs.query_completion_keyword");
    let function = crate::l10n::t("object_tree.kind_function");
    match &analysis.local {
        LocalTerms::Statement => {
            for word in "SELECT INSERT UPDATE DELETE CREATE DROP ALTER WITH BEGIN COMMIT ROLLBACK"
                .split_ascii_whitespace()
            {
                offer(word, CandidateKind::Keyword, keyword);
            }
            if profile != Profile::SQLite {
                offer("SET", CandidateKind::Keyword, keyword);
            }
        }
        LocalTerms::Clauses(words) => {
            for word in words {
                offer(word, CandidateKind::Keyword, keyword);
            }
        }
        LocalTerms::Projection { .. }
        | LocalTerms::Expression
        | LocalTerms::AggregateExpression
        | LocalTerms::Function { .. } => {
            if let LocalTerms::Function {
                aggregates,
                wildcard_argument: true,
            } = analysis.local
            {
                if aggregates {
                    offer("COUNT", CandidateKind::Function, function);
                }
                return candidates;
            }
            if let LocalTerms::Projection { first, wildcard } = analysis.local {
                if wildcard {
                    offer(
                        "*",
                        CandidateKind::Operator,
                        crate::l10n::t("tabs.query_completion_wildcard"),
                    );
                }
                if first {
                    offer("DISTINCT", CandidateKind::Keyword, keyword);
                }
            }
            if matches!(
                analysis.local,
                LocalTerms::Projection { .. }
                    | LocalTerms::AggregateExpression
                    | LocalTerms::Function {
                        aggregates: true,
                        ..
                    }
            ) {
                for word in "AVG COUNT MAX MIN SUM".split_ascii_whitespace() {
                    offer(word, CandidateKind::Function, function);
                }
                if profile != Profile::Ansi {
                    offer("GROUP_CONCAT", CandidateKind::Function, function);
                }
                if profile == Profile::SQLite {
                    offer("TOTAL", CandidateKind::Function, function);
                }
            }
            for word in "ABS COALESCE LENGTH LOWER NULLIF REPLACE ROUND SUBSTR TRIM UPPER"
                .split_ascii_whitespace()
            {
                offer(word, CandidateKind::Function, function);
            }
            let dialect = match profile {
                Profile::SQLite => "DATE DATETIME HEX SQLITE_VERSION STRFTIME TYPEOF",
                Profile::MariaDefault | Profile::MariaUnknown | Profile::MariaSession { .. } => {
                    "CONCAT CURDATE DATE_FORMAT IF IFNULL NOW VERSION"
                }
                Profile::Ansi | Profile::PostgreSql | Profile::SqlServer => "",
            };
            for word in dialect.split_ascii_whitespace() {
                offer(word, CandidateKind::Function, function);
            }
        }
        LocalTerms::None => (),
    }
    candidates
}

fn metadata_candidate(
    row: Row,
    profile: Profile,
    quote: Option<char>,
    prefix: &str,
) -> Option<Candidate> {
    if !row.name.to_lowercase().starts_with(prefix) {
        return None;
    }
    let kind = match row.kind {
        RowKind::Object(ObjectKind::Catalog) => CandidateKind::Database,
        RowKind::Object(ObjectKind::Schema) => CandidateKind::Schema,
        RowKind::Object(ObjectKind::Table) => CandidateKind::Table,
        RowKind::Object(ObjectKind::View) => CandidateKind::View,
        RowKind::Object(_) => return None,
        RowKind::Field => CandidateKind::Field,
        RowKind::Alias if !prefix.is_empty() => CandidateKind::Alias,
        RowKind::Alias => return None,
    };
    let mut text = sqarvo_sql_analysis::completion_identifier(&row.name, profile, quote);
    if let Some(q) = row.qualifier {
        text = format!(
            "{}.{text}",
            sqarvo_sql_analysis::identifier_sql(&q, profile)
        );
    }
    Some(Candidate {
        text,
        name: row.name,
        detail: row.detail,
        kind,
    })
}

pub(super) fn install(set: &Rc<TabSet>, id: &str, page: &Rc<SqlPage>) {
    let weak = Rc::downgrade(set);
    let id = id.to_owned();
    let current = Rc::new(move || identity(weak.upgrade()?.as_ref(), &id));
    let gate = page.bind_analysis_context({
        let current = current.clone();
        move || current().map(|i| format!("{i:?}"))
    });
    let weak_page = Rc::downgrade(page);
    install_editor(
        set.context.worker.clone(),
        page.completion_view(),
        current,
        gate,
        true,
        |invalidate| page.bind_completion_invalidation(invalidate),
        move |message| {
            if let Some(page) = weak_page.upgrade() {
                page.show_binding_status(Some(message));
            }
        },
    );
}

pub(super) struct ViewCompletionContext {
    pub profile: String,
    pub browse_session: String,
    pub catalog: String,
    pub driver: Option<String>,
    pub profile_revision: u64,
    pub structure_epoch: u64,
}

pub(super) fn install_for_view(
    set: &Rc<TabSet>,
    tab_id: &str,
    editor: &crate::sql_editor::SqlEditor,
    context: impl Fn() -> Option<ViewCompletionContext> + 'static,
) {
    let id = tab_id.to_owned();
    let current = Rc::new(move || {
        let view = context()?;
        Some(Identity {
            tab: id.clone(),
            profile: view.profile,
            session: Some(view.browse_session),
            browse_metadata: true,
            generation: view.profile_revision,
            db_revision: 0,
            catalog: view.catalog,
            driver: view.driver,
            epoch: 0,
            schema_epoch: view.structure_epoch,
        })
    });
    let gate = editor.bind_analysis_context({
        let current = current.clone();
        move || current().map(|i| format!("{i:?}"))
    });
    install_editor(
        set.context.worker.clone(),
        editor.source_view(),
        current,
        gate,
        false,
        |_| {},
        |_| {},
    );
}

type Invalidate = Box<dyn Fn(&super::structure::Change) -> bool>;

fn install_editor(
    worker: Rc<crate::backend::worker::WorkerHandle>,
    view: &sourceview5::View,
    current: Rc<impl Fn() -> Option<Identity> + 'static>,
    gate: Arc<tokio::sync::Mutex<()>>,
    include_view_sources: bool,
    bind_invalidation: impl FnOnce(Invalidate),
    on_error: impl Fn(&str) + 'static,
) {
    let sequence = Cell::new(0u64);
    let stamp = Rc::new(RefCell::new(None::<(u64, Identity)>));
    let cache = Rc::new(RefCell::new(None::<Cache>));
    let cancel = Rc::new(RefCell::new(None::<Arc<AtomicBool>>));
    let active = Rc::new(RefCell::new(None::<futures_util::future::AbortHandle>));
    bind_invalidation(Box::new({
        let cache = Rc::clone(&cache);
        let active = Rc::clone(&active);
        let cancel = Rc::clone(&cancel);
        let stamp = Rc::clone(&stamp);
        move |change| {
            let affected = cache.borrow().as_ref().is_some_and(|cached| {
                let (identity, lookup) = &cached.key;
                let resolved = cached.fetch.peek().and_then(|result| {
                    result
                        .as_ref()?
                        .as_ref()
                        .ok()
                        .map(|rows| rows.relations.as_slice())
                });
                change.affects_completion(
                    &identity.catalog,
                    lookup,
                    resolved,
                    identity.driver.as_deref(),
                )
            });
            if affected {
                if let Some(stale) = cache.take()
                    && crate::qa::enabled()
                {
                    eprintln!("[qa.sql-completion] cache invalidated {}", stale.key.0.tab);
                }
                stamp.take();
                if let Some(job) = active.take() {
                    job.abort();
                }
                if let Some(flag) = cancel.take() {
                    flag.store(true, Ordering::Release);
                }
            }
            affected
        }
    }));
    {
        let cache = cache.clone();
        let active = active.clone();
        let cancel = cancel.clone();
        view.connect_unmap(move |_| {
            if let Some(job) = active.take() {
                job.abort();
            }
            if let Some(flag) = cancel.take() {
                flag.store(true, Ordering::Release);
            }
            cache.take();
        });
    }
    {
        let active = active.clone();
        let cancel = cancel.clone();
        view.buffer().connect_changed(move |_| {
            if let Some(job) = active.take() {
                job.abort();
            }
            if let Some(flag) = cancel.take() {
                flag.store(true, Ordering::Release);
            }
        });
    }
    let on_error = Rc::new(on_error);
    let valid = {
        let current = current.clone();
        let stamp = stamp.clone();
        move |serial| {
            stamp
                .borrow()
                .as_ref()
                .is_some_and(|(n, i)| *n == serial && current().as_ref() == Some(i))
        }
    };
    completion::install(
        view,
        move |request| {
            let (abort, registration) = futures_util::future::AbortHandle::new_pair();
            if let Some(old) = active.replace(Some(abort)) {
                old.abort();
            }
            let gate = gate.clone();
            let ident = current();
            let serial = sequence.get().wrapping_add(1);
            sequence.set(serial);
            stamp.replace(ident.clone().map(|i| (serial, i)));
            let flag = Arc::new(AtomicBool::new(false));
            if let Some(old) = cancel.replace(Some(flag.clone())) {
                old.store(true, Ordering::Release);
            }
            let cache = cache.clone();
            let worker = worker.clone();
            let current = current.clone();
            let on_error = on_error.clone();
            Box::pin(async move {
                futures_util::future::Abortable::new(
                    async move {
                        let ident = ident?;
                        let profile = Profile::from_driver(ident.driver.as_deref());
                        let deadline = Instant::now() + Duration::from_millis(250);
                        let permit = gate.lock_owned().await;
                        let analyzed = gtk::gio::spawn_blocking(move || {
                            sqarvo_sql_analysis::try_job(|| {
                                let _permit = permit;
                                let result = sqarvo_sql_analysis::completion(
                                    &request.sql,
                                    usize::try_from(request.cursor).ok()?,
                                    request.explicit,
                                    profile,
                                    &flag,
                                )?;
                                let offset = |byte| {
                                    sqarvo_sql_analysis::character_at(&request.sql, byte)
                                        .and_then(|c| i32::try_from(c).ok())
                                };
                                Some((
                                    offset(result.range.start)?..offset(result.range.end)?,
                                    result,
                                ))
                            })
                            .flatten()
                        })
                        .await
                        .ok()??;
                        let (range, analysis) = analyzed;
                        if current().as_ref() != Some(&ident) || Instant::now() > deadline {
                            return None;
                        }
                        let mut candidates = local_candidates(&analysis, profile);
                        if analysis.scope != Scope::Local
                            && let Some(session) = ident.session.clone()
                        {
                            let key =
                                (ident.clone(), Lookup::new(analysis.scope, &analysis.prefix));
                            let fetch = {
                                let mut slot = cache.borrow_mut();
                                let miss = slot.as_ref().is_none_or(|c| {
                                    c.key != key || c.at.elapsed() > Duration::from_secs(15)
                                });
                                if crate::qa::enabled() {
                                    let source = if miss { "miss" } else { "hit" };
                                    eprintln!("[qa.sql-completion] cache {source} {}", ident.tab);
                                }
                                if miss {
                                    let worker = worker.clone();
                                    let scope = key.1.clone();
                                    let id = ident.tab.clone();
                                    let db = ident.catalog.clone();
                                    let browse = ident.browse_metadata;
                                    *slot = Some(Cache {
                                        key,
                                        at: Instant::now(),
                                        fetch: async move {
                                            if browse {
                                                worker
                                                    .browse_editor_metadata(session, db, scope)
                                                    .await
                                            } else {
                                                worker.editor_metadata(id, session, db, scope).await
                                            }
                                        }
                                        .boxed_local()
                                        .shared(),
                                    });
                                }
                                slot.as_ref()?.fetch.clone()
                            };
                            let result = fetch.await?;
                            if current().as_ref() != Some(&ident) {
                                return None;
                            }
                            match result {
                                Ok(rows) => {
                                    let prefix = analysis.prefix.to_lowercase();
                                    let mut remote = rows
                                        .candidates
                                        .into_iter()
                                        .filter(|row| {
                                            include_view_sources
                                                || !matches!(
                                                    row.kind,
                                                    RowKind::Object(ObjectKind::View)
                                                )
                                        })
                                        .filter_map(|r| {
                                            metadata_candidate(r, profile, analysis.quote, &prefix)
                                        })
                                        .collect::<Vec<_>>();
                                    remote.append(&mut candidates);
                                    candidates = remote;
                                }
                                Err(message) => on_error(&message),
                            }
                        }
                        let mut seen = std::collections::HashSet::new();
                        candidates
                            .retain(|c| seen.insert((c.kind, c.text.clone(), c.detail.clone())));
                        for c in &mut candidates {
                            if analysis.leading_space {
                                c.text.insert(0, ' ');
                            }
                            if analysis.adjacent_word
                                && c.text
                                    .ends_with(|ch: char| ch == '_' || ch.is_alphanumeric())
                            {
                                c.text.push(' ');
                            }
                        }
                        (Instant::now() <= deadline).then_some(Batch {
                            identity: serial,
                            range,
                            candidates,
                        })
                    },
                    registration,
                )
                .await
                .ok()
                .flatten()
            })
        },
        valid,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_at(sql: &str, profile: Profile) -> Vec<String> {
        let marker = sql.find('|').unwrap();
        let result = sqarvo_sql_analysis::completion(
            &sql.replace('|', ""),
            sql[..marker].chars().count(),
            true,
            profile,
            &AtomicBool::new(false),
        )
        .unwrap();
        local_candidates(&result, profile)
            .into_iter()
            .map(|c| c.name)
            .collect()
    }

    #[test]
    fn reliable_contexts_never_mix_the_full_local_vocabulary() {
        assert_eq!(local_at("sEL|", Profile::Ansi), ["SELECT"]);
        for sql in [
            "SELECT * FROM |",
            "SELECT * FROM \"main\".|",
            "SELECT a.| FROM orders a",
            "SELECT alias.| FROM orders a",
            "SELECT * FROM orders o JOIN |",
        ] {
            assert!(local_at(sql, Profile::SQLite).is_empty(), "{sql}");
        }
        let projection = local_at("SELECT | FROM orders", Profile::SQLite);
        for name in ["*", "DISTINCT", "COUNT", "ABS"] {
            assert!(projection.iter().any(|s| s == name), "{name}");
        }
        for name in ["SELECT", "FROM", "JOIN", "WHERE", "INSERT", "NOW"] {
            assert!(!projection.iter().any(|s| s == name), "{name}");
        }
        let pred = local_at("SELECT * FROM orders WHERE |", Profile::MariaUnknown);
        assert!(pred.iter().any(|s| s == "NOW"));
        for name in ["*", "DISTINCT", "AVG", "COUNT", "SUM", "STRFTIME"] {
            assert!(!pred.iter().any(|s| s == name), "{name}");
        }
        assert!(
            local_at("SELECT id FROM orders ORDER BY co|", Profile::MariaUnknown)
                .iter()
                .any(|s| s == "COUNT")
        );
        assert!(
            !local_at("SELECT id, | FROM orders", Profile::MariaUnknown)
                .iter()
                .any(|s| s == "*")
        );
    }
}
