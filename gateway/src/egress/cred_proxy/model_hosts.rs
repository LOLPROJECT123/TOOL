//! Which addresses are an AI model provider's API.
//!
//! The spending limits count calls made through TOOL's providers, so a
//! manifest entry may not name a provider's API. This is a list of known
//! providers: it can never be complete, and it grows as providers appear.
//!
//! A host that only serves models is listed whole, subdomains included. A
//! host that also serves other things is listed with the paths that reach a
//! model (`*` stands for one path segment).

/// Why an entry is refused.
pub const REFUSAL: &str = "This address belongs to an AI model provider. Add it under providers instead, so your spending limits count it.";

/// Hosts that only serve model APIs.
const WHOLE: &[&str] = &[
    // Base URLs TOOL's own providers use, and their other regions.
    "api.anthropic.com",                 // docs.anthropic.com
    "generativelanguage.googleapis.com", // ai.google.dev
    "api.openai.com",                    // platform.openai.com
    "api.deepseek.com",                  // api-docs.deepseek.com
    "api.minimax.io",                    // platform.minimax.io
    "maas.aliyuncs.com",                 // alibabacloud.com/help/model-studio/base-url
    // learn.microsoft.com/azure/foundry/foundry-models/concepts/endpoints
    "openai.azure.com",
    "models.inference.ai.azure.com",
    "models.ai.azure.com",
    "api.x.ai",        // docs.x.ai
    "api.together.ai", // docs.together.ai/docs/inference/openai-compatibility
    "api.together.xyz",
    // Not checked against the vendor's page:
    "openai.azure.us",
    "openai.azure.cn",
    "api.minimaxi.com",
    "api.minimax.chat",
    "api.mistral.ai",
    "codestral.mistral.ai",
    "api.groq.com",
    "api.fireworks.ai",
    "api.cohere.com",
    "api.cohere.ai",
    "api.perplexity.ai",
    "router.huggingface.co",
    "api-inference.huggingface.co",
    "endpoints.huggingface.cloud",
    "models.github.ai",
    "api.githubcopilot.com",
    "integrate.api.nvidia.com",
    "api.cerebras.ai",
    "api.sambanova.ai",
    "api.deepinfra.com",
    "api.moonshot.ai",
    "api.moonshot.cn",
    "api.z.ai",
    "open.bigmodel.cn",
    "api.novita.ai",
    "api.replicate.com",
    "gateway.ai.cloudflare.com",
    "claude.googleapis.com",
    "generativelanguage.mtls.googleapis.com",
    "firebasevertexai.googleapis.com",
    "api.ai21.com",
    "ark.ap-southeast.bytepluses.com",
    "inference.baseten.co",
    "api.baseten.co",
    "api.voyageai.com",
    "ai-gateway.vercel.sh",
    "api.studio.nebius.ai",
    "api.studio.nebius.com",
    "api.tokenfactory.nebius.com",
];

// learn.microsoft.com/azure/foundry/foundry-models/concepts/endpoints
const AZURE_PATHS: &[&str] = &["openai", "models", "anthropic", "providers"];
// learn.microsoft.com/azure/databricks (serving endpoints) and
// docs.databricks.com/aws/en/ai-gateway/query-endpoints-beta
const DATABRICKS_PATHS: &[&str] = &["serving-endpoints", "ai-gateway", "api/2.0/serving-endpoints"];
// (`providers` not checked against the vendor's page)
const FOUNDRY_PATHS: &[&str] = &["openai", "models", "anthropic", "providers", "api/projects"];

/// Hosts that also serve other things, with the paths that reach a model.
const BY_PATH: &[(&str, &[&str])] = &[
    ("openrouter.ai", &["api"]),   // openrouter.ai/docs (not checked against the vendor's page)
    ("opencode.ai", &["zen"]),     // opencode.ai/docs/zen
    ("services.ai.azure.com", FOUNDRY_PATHS),
    ("cognitiveservices.azure.com", AZURE_PATHS),
    ("azuredatabricks.net", DATABRICKS_PATHS),
    ("cloud.databricks.com", DATABRICKS_PATHS),
    ("gcp.databricks.com", DATABRICKS_PATHS),
    // Not checked against the vendor's page:
    ("cognitiveservices.azure.us", AZURE_PATHS),
    ("cognitiveservices.azure.cn", AZURE_PATHS),
    ("ollama.com", &["api", "v1"]),
    ("api.cloudflare.com", &["client/v4/accounts/*/ai"]),
    ("services.ai.azure.us", FOUNDRY_PATHS),
    ("api.cognitive.microsoft.com", AZURE_PATHS),
    ("api.cognitive.microsoft.us", AZURE_PATHS),
    ("api.cognitive.azure.cn", AZURE_PATHS),
    ("databricks.azure.cn", DATABRICKS_PATHS),
    ("chatgpt.com", &["backend-api/codex"]),
];

// docs.cloud.google.com/vertex-ai/generative-ai/docs/reference/rest
const VERTEX_PATHS: &[&str] = &[
    "*/publishers",
    "*/projects/*/locations/*/publishers",
    "*/projects/*/locations/*/endpoints",
    // Not checked against the vendor's page:
    "*/projects/*/locations/*/batchpredictionjobs",
];

const EVERYTHING: &[&str] = &[""];

/// The model paths of `host` (already normalised); none when it is not a
/// provider's.
fn model_paths(host: &str) -> &'static [&'static str] {
    let under = |domain: &str| host == domain || host.strip_suffix(domain).is_some_and(|sub| sub.ends_with('.'));
    let label = |test: &dyn Fn(&str) -> bool| host.split('.').any(test);
    if WHOLE.iter().any(|d| under(d)) {
        return EVERYTHING;
    }
    if let Some((_, paths)) = BY_PATH.iter().find(|(d, _)| under(d)) {
        return paths;
    }
    // docs.aws.amazon.com/general/latest/gr/bedrock.html and
    // docs.aws.amazon.com/bedrock/latest/userguide/endpoints.html
    // (.com.cn not checked against the vendor's page).
    // (`.eu` and the Anthropic host not checked either).
    if under("amazonaws.com") || under("amazonaws.com.cn") || under("amazonaws.eu") || under("api.aws") {
        let serves_models = |l: &str| {
            matches!(
                l,
                "bedrock-runtime" | "bedrock-runtime-fips" | "bedrock-agent-runtime" | "bedrock-agent-runtime-fips" | "bedrock-mantle"
                    | "aws-external-anthropic"
            )
        };
        if label(&serves_models) {
            return EVERYTHING;
        }
        if label(&|l| l == "bedrock" || l == "bedrock-fips") {
            return &["model-invocation-job", "model-invocation-jobs", "evaluation-jobs"];
        }
    }
    // Regional hosts under rep.googleapis.com not checked against the
    // vendor's page.
    if under("googleapis.com") && label(&|l| l == "aiplatform" || l.ends_with("-aiplatform")) {
        return VERTEX_PATHS;
    }
    // Volcengine (not checked against the vendor's page).
    if under("volces.com") && label(&|l| l == "ark") {
        return EVERYTHING;
    }
    // alibabacloud.com/help/model-studio/base-url
    if under("aliyuncs.com") && label(&|l| l == "dashscope" || l.starts_with("dashscope-")) {
        return EVERYTHING;
    }
    &[]
}

/// The host of `host[:port]` as the sending client reads it, without a
/// trailing dot.
fn normalised(host_port: &str) -> Option<String> {
    let url = reqwest::Url::parse(&format!("http://{}/", host_port)).ok()?;
    Some(url.host_str()?.trim_end_matches('.').to_ascii_lowercase())
}

fn segments(path: &str) -> Vec<String> {
    path.split('/').filter(|s| !s.is_empty()).map(str::to_ascii_lowercase).collect()
}

/// Can a request to `host_port` under `prefix` reach the address `url`? Same
/// host and port, and the prefix inside its path or its path inside the prefix.
pub fn reaches_address(host_port: &str, prefix: &str, url: &reqwest::Url) -> bool {
    let port = |u: &reqwest::Url| u.port_or_known_default();
    let Ok(entry) = reqwest::Url::parse(&format!("https://{}/", host_port)) else {
        return false;
    };
    normalised(host_port) == url.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase())
        && port(&entry) == port(url)
        && segments(url.path()).iter().zip(&segments(prefix)).all(|(a, b)| a == b)
}

/// Can a request to `host_port` under `prefix` reach a model API? True when
/// the prefix is inside a model path, or a model path is inside the prefix.
pub fn reaches_model_api(host_port: &str, prefix: &str) -> bool {
    let Some(host) = normalised(host_port) else {
        return false;
    };
    let prefix = segments(prefix);
    model_paths(&host)
        .iter()
        .any(|model| segments(model).iter().zip(&prefix).all(|(m, p)| m == "*" || m == p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_judged_as_the_client_reads_them() {
        for host in [
            "api.openai.com",
            "API.OpenAI.Com",
            "api.openai.com.",
            "api.openai.com:443",
            "api.openai.com.:8443",
            "eu.api.openai.com",
            "api\u{ff0e}openai\u{ff0e}com",
            "bedrock-runtime-fips.us-gov-west-1.amazonaws.com",
            "bedrock-runtime.cn-north-1.amazonaws.com.cn",
            "vpce-1.bedrock-runtime.us-east-1.vpce.amazonaws.com",
            "bedrock-mantle.us-east-2.api.aws",
            "dashscope-intl.aliyuncs.com",
            "ws1.cn-beijing.maas.aliyuncs.com",
            "res.openai.azure.us",
            "api.githubcopilot.com",
            "aws-external-anthropic.us-west-2.api.aws",
            "claude.googleapis.com",
            "generativelanguage.mtls.googleapis.com",
            "bedrock-runtime.eusc-de-east-1.amazonaws.eu",
            "ark.cn-beijing.volces.com",
        ] {
            assert!(reaches_model_api(host, "/anything"), "{host}");
        }
        for host in [
            "notopenai.com",
            "api.openai.com.example.org",
            "openai.com",
            "example.com",
            "dashscope.example.com",
            "bedrock-runtime.example.com",
            "s3.us-east-1.amazonaws.com",
            "oss-cn-hangzhou.aliyuncs.com",
            "storage.googleapis.com",
            "127.0.0.1:11434",
        ] {
            assert!(!reaches_model_api(host, "/"), "{host}");
        }
    }

    #[test]
    fn hosts_with_other_services_are_judged_by_path() {
        for (host, prefix) in [
            ("openrouter.ai", "/"),
            ("openrouter.ai", "/API//v1/"),
            ("opencode.ai", "/zen/v1"),
            ("bedrock.us-east-1.amazonaws.com", "/model-invocation-job"),
            ("r.services.ai.azure.com", "/api/projects/p"),
            ("r.cognitiveservices.azure.com", "/openai"),
            ("aiplatform.googleapis.com", "/v1/publishers/google"),
            ("aiplatform.us.rep.googleapis.com", "/v1/projects/p"),
            ("europe-west4-aiplatform.googleapis.com", "/v1beta1/projects/p/locations/l/endpoints/openapi"),
            ("w.cloud.databricks.com", "/api"),
            ("ollama.com", "/v1/chat"),
            ("eastus.api.cognitive.microsoft.com", "/openai"),
            ("r.cognitiveservices.azure.com", "/providers/x"),
            ("chatgpt.com", "/backend-api/codex"),
            ("aiplatform.googleapis.com", "/v1/projects/p/locations/l/batchPredictionJobs"),
            ("api.cloudflare.com", "/client/v4/accounts/abc"),
        ] {
            assert!(reaches_model_api(host, prefix), "{host}{prefix}");
        }
        for (host, prefix) in [
            ("openrouter.ai", "/docs"),
            ("opencode.ai", "/zenith"),
            ("bedrock.us-east-1.amazonaws.com", "/foundation-models"),
            ("r.services.ai.azure.com", "/speechtotext"),
            ("aiplatform.googleapis.com", "/v1/projects/p/locations/l/datasets"),
            ("w.cloud.databricks.com", "/api/2.0/clusters"),
            ("ollama.com", "/library"),
            ("eastus.api.cognitive.microsoft.com", "/vision"),
            ("chatgpt.com", "/backend-api/conversations"),
            ("api.cloudflare.com", "/client/v4/zones"),
        ] {
            assert!(!reaches_model_api(host, prefix), "{host}{prefix}");
        }
    }
}
