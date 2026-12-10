//! `lh`: headless LearnHarness for scripting and smoke tests.
//!
//!   lh chats
//!   lh new "what I want to learn" [--practice]
//!   lh say <chat> "text"
//!   lh answer <chat> <tool_call_id> [--pick N]... [--text ..] [--dont-know] [--skip]
//!   lh view <chat> [--json]
//!   lh models [--provider P]
//!   lh set-model <provider> <id> [--thinking LEVEL]
//!   lh set-key <ENV_VAR> <value>
//!   lh set-custom-model <BASE_URL> <MODEL_ID> [--context N] [--max-tokens N] [--image] [--reasoning]
//!
//! Uses LH_DATA_DIR / LH_AUTH_FILE (default: the desktop app's locations).

use clap::{Parser, Subcommand};
use lh_server::*;

#[derive(Parser)]
#[command(name = "lh", about = "LearnHarness (Rust) command line")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    Chats,
    New { text: String, #[arg(long)] practice: bool },
    Say { chat: String, text: String },
    Answer {
        chat: String,
        tool_call_id: String,
        #[arg(long = "pick")]
        pick: Vec<usize>,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        thinking: Option<String>,
        #[arg(long)]
        dont_know: bool,
        #[arg(long)]
        skip: bool,
    },
    View { chat: String, #[arg(long)] json: bool },
    Models { #[arg(long)] provider: Option<String> },
    SetModel { provider: String, id: String, #[arg(long)] thinking: Option<String> },
    SetKey { env_var: String, value: String },
    /// Configure (upsert) one model on the custom OpenAI-compatible endpoint.
    /// Does not bind a key or set a slot: run `set-key CUSTOM_OPENAI_API_KEY`
    /// to bind the credential, then `set-model custom <MODEL_ID>`.
    SetCustomModel {
        base_url: String,
        model_id: String,
        #[arg(long)]
        context: Option<u64>,
        #[arg(long = "max-tokens")]
        max_tokens: Option<u64>,
        #[arg(long)]
        image: bool,
        #[arg(long)]
        reasoning: bool,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_writer(std::io::stderr).init();
    let cli = Cli::parse();
    let app = App::start(AppConfig::from_env()).await?;
    match cli.cmd {
        Cmd::Chats => {
            for c in app.list_chats()? {
                println!("{}  {}  {}{}", c.id, c.updated_at, c.title, if c.practice { "  [practice]" } else { "" });
            }
        }
        Cmd::New { text, practice } => {
            let mut rx = app.subscribe();
            let id = app.create_chat(practice, text).await?;
            println!("chat {id}");
            wait(&mut rx, &id).await;
            print_view(&app.view(&id)?);
        }
        Cmd::Say { chat, text } => {
            let mut rx = app.subscribe();
            app.send_message(&chat, text).await?;
            wait(&mut rx, &chat).await;
            print_view(&app.view(&chat)?);
        }
        Cmd::Answer { chat, tool_call_id, pick, text, thinking, dont_know, skip } => {
            let mut rx = app.subscribe();
            let answer = lh_core::question::QuestionAnswer { selected: pick, text, thinking, reading_thinking: None, dont_know, dismissed: skip, confidence: None };
            app.answer_question(&chat, &tool_call_id, answer).await?;
            if app.is_running(&chat) {
                wait(&mut rx, &chat).await;
            }
            print_view(&app.view(&chat)?);
        }
        Cmd::View { chat, json } => {
            let v = app.view(&chat)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                print_view(&v);
            }
        }
        Cmd::Models { provider } => {
            for m in app.models().await? {
                if provider.as_deref().is_none_or(|p| p == m.provider) {
                    println!("{}{}  {}  {:?}", if m.key_present { "* " } else { "  " }, m.provider, m.id, m.thinking_levels);
                }
            }
        }
        Cmd::SetModel { provider, id, thinking } => {
            app.set_model_slot("strong", &provider, &id, thinking.as_deref())?;
            println!("strong = {provider}/{id}");
        }
        Cmd::SetKey { env_var, value } => {
            if env_var == lh_core::custom_provider_auth::CUSTOM_PROVIDER_ENV_VAR {
                // The custom key is endpoint-bound (TS keys.ts refuses the
                // generic write): store the pair + binding nonce atomically.
                set_custom_key(&app, &value)?;
            } else {
                app.set_api_key(&env_var, Some(value)).await?;
            }
            println!("saved {env_var}");
        }
        Cmd::SetCustomModel { base_url, model_id, context, max_tokens, image, reasoning } => {
            set_custom_model(&app, &base_url, &model_id, context, max_tokens, image, reasoning)?;
            let shown = lh_core::custom_provider_auth::normalize_base_url(&base_url);
            println!("custom endpoint {shown} model {model_id}");
            println!("next: lh set-model custom {model_id}");
        }
    }
    Ok(())
}

/// `lh set-key CUSTOM_OPENAI_API_KEY <key>` — the binding write path of the
/// TS custom endpoint editor (`server/custom-provider-http.ts:140-144`
/// commit): mint/reuse the 32-hex binding id, write the auth pair first
/// (binding string + file key in one atomic record), then point settings'
/// `customProvider` at the same id/mode. On a settings-write failure the
/// old pair is restored best-effort (TS commit rollback), so a half-written
/// pair fails closed instead of silently authorizing.
fn set_custom_key(app: &App, raw_value: &str) -> anyhow::Result<()> {
    use lh_core::custom_provider_auth::{
        custom_binding_matches, CustomAuthBinding, AUTH_MODE_API_KEY,
    };
    let supplied = raw_value.trim();
    if supplied.is_empty() {
        anyhow::bail!("Choose Keyless to clear authentication (no CLI keyless unset; use the endpoint editor)");
    }
    // TS POST refuses a supplied key while the environment owns the
    // effective one (custom-provider-http.ts:116-117); under the
    // fresh-user switch the env key does not count as owned.
    let env_owned = std::env::var_os("LH_IGNORE_ENV_KEYS").is_none_or(|v| v != "1")
        && std::env::var_os(lh_core::custom_provider_auth::CUSTOM_PROVIDER_ENV_VAR).is_some();
    if env_owned {
        anyhow::bail!(
            "Environment owns the effective key. Change the environment or explicitly reuse that key."
        );
    }
    let auth = lh_store::AuthStore::new(&app.config().auth_file);
    let settings_store = lh_store::SettingsStore::new(&app.config().data_dir);
    let mut settings = settings_store.load()?;
    let mut cp = settings.custom_provider().unwrap_or_default();
    let base = cp.base_url.clone();
    if base.is_empty() {
        // No endpoint configured yet: a binding cannot name an empty URL
        // (TS parse rejects it), so store just the file key. Running
        // set-custom-model then this command binds it for real.
        auth.write_custom_auth(None, Some(supplied))?;
        if cp.auth_mode.is_none() {
            cp.auth_mode = Some(AUTH_MODE_API_KEY.to_string());
            settings.set_custom_provider(Some(&cp));
            settings_store.save(&settings)?;
        }
        println!("note: no custom base URL configured yet — run set-custom-model, then set-key again to bind the key");
        return Ok(());
    }
    let (old_binding, old_file_key) = auth.read_custom_auth()?;
    // Reuse the nonce only while the stored binding still matches this
    // exact config (id + baseUrl + apiKey mode); otherwise mint a fresh one
    // (TS POST mints per commit; a moved endpoint must not reuse).
    let id = if custom_binding_matches(Some(&cp), old_binding.as_ref())
        && old_binding.as_ref().is_some_and(|b| b.auth_mode == AUTH_MODE_API_KEY)
    {
        cp.credential_binding_id.clone().expect("matched binding implies the id")
    } else {
        // 16 random bytes as 32 lowercase hex (TS randomBytes(16).toString("hex")).
        lh_core::ids::uuid_v4().replace('-', "")
    };
    let binding = CustomAuthBinding {
        version: 1,
        id: id.clone(),
        base_url: Some(base.clone()),
        auth_mode: AUTH_MODE_API_KEY.to_string(),
        // Not env-owned here (refused above): the file key names this URL.
        file_key_base_url: Some(base.clone()),
    };
    // Auth pair FIRST, settings nonce SECOND (TS commit order).
    auth.write_custom_auth(Some(&binding), Some(supplied))?;
    cp.credential_binding_id = Some(id);
    cp.auth_mode = Some(AUTH_MODE_API_KEY.to_string());
    settings.set_custom_provider(Some(&cp));
    if let Err(e) = settings_store.save(&settings) {
        let _ = auth.write_custom_auth(old_binding.as_ref(), old_file_key.as_deref());
        return Err(e.into());
    }
    Ok(())
}

/// `lh set-custom-model <BASE_URL> <MODEL_ID> [...]` — upsert one model on
/// the custom endpoint config (normalized base URL, apiKey mode when unset).
/// Deliberately does NOT mint a binding or touch the slot: the operator
/// binds the key (`set-key CUSTOM_OPENAI_API_KEY`) and picks the model
/// (`set-model custom <id>`) as separate, explicit steps.
#[allow(clippy::too_many_arguments)]
fn set_custom_model(
    app: &App,
    base_url: &str,
    model_id: &str,
    context: Option<u64>,
    max_tokens: Option<u64>,
    image: bool,
    reasoning: bool,
) -> anyhow::Result<()> {
    use lh_core::custom_provider_auth::AUTH_MODE_API_KEY;
    use lh_core::settings::CustomModel;
    let normalized = lh_core::custom_provider_auth::normalize_base_url(base_url);
    if normalized.is_empty() {
        anyhow::bail!("Base URL must be a valid http(s) URL");
    }
    let id = model_id.trim();
    if id.is_empty() {
        anyhow::bail!("model id cannot be empty");
    }
    let settings_store = lh_store::SettingsStore::new(&app.config().data_dir);
    let mut settings = settings_store.load()?;
    let mut cp = settings.custom_provider().unwrap_or_default();
    cp.base_url = normalized;
    if cp.auth_mode.is_none() {
        cp.auth_mode = Some(AUTH_MODE_API_KEY.to_string());
    }
    // Upsert: flags only ever add declarations; limits replace when given.
    match cp.models.iter_mut().find(|m| m.id == id) {
        Some(existing) => {
            existing.image |= image;
            existing.reasoning |= reasoning;
            if context.is_some() {
                existing.context = context;
            }
            if max_tokens.is_some() {
                existing.max_tokens = max_tokens;
            }
        }
        None => cp.models.push(CustomModel {
            id: id.to_string(),
            image,
            reasoning,
            context,
            max_tokens,
        }),
    }
    settings.set_custom_provider(Some(&cp));
    settings_store.save(&settings)?;
    if cp.credential_binding_id.is_none() && cp.auth_mode.as_deref() == Some(AUTH_MODE_API_KEY) {
        println!("note: not bound yet — run: lh set-key CUSTOM_OPENAI_API_KEY <key>");
    }
    Ok(())
}

/// Wait for turns to settle (including a probe→teacher handoff turn).
async fn wait(rx: &mut tokio::sync::broadcast::Receiver<AppEvent>, chat: &str) {
    loop {
        match rx.recv().await {
            Ok(AppEvent::Streaming { chat_id, .. }) if chat_id == chat => eprint!("."),
            Ok(AppEvent::TurnSettled { chat_id, error }) if chat_id == chat => {
                eprintln!();
                if let Some(e) = error {
                    eprintln!("turn failed: {e}");
                    return;
                }
                // a handoff turn may follow immediately
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                match rx.try_recv() {
                    Ok(AppEvent::TurnStarted { chat_id }) if chat_id == chat => continue,
                    _ => return,
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            _ => {}
        }
    }
}

fn print_view(v: &SessionView) {
    println!("── {} ──", v.title);
    for item in &v.items {
        match item {
            ViewItem::User { text, .. } => println!("\n> {text}"),
            ViewItem::Assistant { markdown, .. } => println!("\n{markdown}"),
            ViewItem::Notice { text } => println!("\n  ({text})"),
            ViewItem::CompactionCut { content, details, .. } => {
                println!("\n  ── context compacted ({} tokens before) ──\n{content}", details.tokens_before)
            }
            ViewItem::CompactionMoment { .. } => println!("\n  (context compacted)"),
            ViewItem::UserThinking { text } => println!("  (your thinking: {text})"),
            ViewItem::Problem { statement } => println!("\n  PROBLEM\n  {statement}"),
            ViewItem::Conclude { outcome, verdict, model_solution } => {
                println!("\n  CONCLUDED: {outcome}\n  {verdict}");
                if !model_solution.is_empty() {
                    println!("  MODEL SOLUTION\n  {model_solution}");
                }
            }
            ViewItem::PhaseDivider { phase, node_count } => match node_count {
                Some(n) => println!("\n  ── {phase} · {n} nodes ──"),
                None => println!("\n  ── {phase} ──"),
            },
            ViewItem::Tool { name, summary, is_error, .. } => println!("  [{name}{}] {summary}", if *is_error { " ✗" } else { "" }),
            ViewItem::Plan { block } => {
                // Frozen snapshot (TS `PlanBlockData`): status per node,
                // current node marked; edges as authored.
                println!(
                    "\n  Plan (current: {}):",
                    block.current.as_deref().unwrap_or("—")
                );
                for node in &block.nodes {
                    let mark = if block.current.as_deref() == Some(node.id.as_str()) {
                        " ← current"
                    } else {
                        ""
                    };
                    println!("    - {} ({}) [{}]{mark}", node.title, node.id, node.status);
                }
                for (a, b) in &block.edges {
                    println!("      {a} → {b}");
                }
            }
            ViewItem::Question(q) => {
                println!("\n  ? [{}] {}  (id {})", q.tool, q.question, q.tool_call_id);
                for o in &q.options {
                    println!("     {}. {}", o.index, o.label);
                }
                if let Some(a) = &q.answer {
                    let mark = match a.correct { Some(true) => " ✓", Some(false) => " ✗", None => "" };
                    println!("     → {}{mark}", a.summary);
                }
            }
        }
    }
    if let Some(e) = &v.error {
        println!("\n  ERROR: {e}");
    }
}
