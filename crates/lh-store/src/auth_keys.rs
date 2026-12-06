//! Names of the keys the app manages. TS: `src/core/auth-keys.ts` and
//! `src/core/custom-provider-auth.ts`.

/// Curated service keys. TS: `AUTH_KEYS` ids.
pub const AUTH_KEY_IDS: [&str; 6] = [
    "DEEPGRAM_API_KEY",
    "TAVILY_API_KEY",
    "BRAVE_API_KEY",
    "EXA_API_KEY",
    "FIRECRAWL_API_KEY",
    "OLLAMA_API_KEY",
];

/// Every distinct env var a model-provider key rides in, in the order of the
/// TS `AUTH_PROVIDER_ENV_VARS` set (built from `AUTH_PROVIDER_KEYS`).
pub const PROVIDER_ENV_VARS: [&str; 37] = [
    "ANT_LING_API_KEY",
    "ANTHROPIC_API_KEY",
    "BASETEN_API_KEY",
    "CEREBRAS_API_KEY",
    "DEEPSEEK_API_KEY",
    "FIREWORKS_API_KEY",
    "GEMINI_API_KEY",
    "GROQ_API_KEY",
    "HF_TOKEN",
    "KIMI_API_KEY",
    "META_API_KEY",
    "MINIMAX_API_KEY",
    "MINIMAX_CN_API_KEY",
    "MISTRAL_API_KEY",
    "MOONSHOT_API_KEY",
    "NVIDIA_API_KEY",
    "OPENAI_API_KEY",
    "OPENCODE_API_KEY",
    "OPENROUTER_API_KEY",
    "QWEN_TOKEN_PLAN_TEAM_API_KEY",
    "QWEN_TOKEN_PLAN_API_KEY",
    "QWEN_TOKEN_PLAN_TEAM_CN_API_KEY",
    "QWEN_TOKEN_PLAN_CN_API_KEY",
    "QWEN_TOKEN_PLAN_INDIVIDUAL_API_KEY",
    "QWEN_TOKEN_PLAN_INDIVIDUAL_CN_API_KEY",
    "RADIUS_API_KEY",
    "TOGETHER_API_KEY",
    "TYPESAFE_API_KEY",
    "AI_GATEWAY_API_KEY",
    "XAI_API_KEY",
    "XIAOMI_API_KEY",
    "XIAOMI_TOKEN_PLAN_AMS_API_KEY",
    "XIAOMI_TOKEN_PLAN_CN_API_KEY",
    "XIAOMI_TOKEN_PLAN_SGP_API_KEY",
    "ZAI_API_KEY",
    "ZAI_CODING_CN_API_KEY",
    // Not in the TS provider table: the custom endpoint's reserved var.
    CUSTOM_PROVIDER_ENV_VAR,
];

/// TS: `CUSTOM_PROVIDER.envVar`. Written only by the custom endpoint editor.
pub const CUSTOM_PROVIDER_ENV_VAR: &str = "CUSTOM_OPENAI_API_KEY";

/// TS: `CUSTOM_AUTH_BINDING`. A reserved record, never a key.
pub const CUSTOM_AUTH_BINDING: &str = "__learnharness_custom_provider_binding";
