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
            let answer = lh_core::question::QuestionAnswer { selected: pick, text, thinking, dont_know, dismissed: skip, confidence: None };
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
            app.set_api_key(&env_var, Some(value)).await?;
            println!("saved {env_var}");
        }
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
