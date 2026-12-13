// Auto-synced from Chompy's RexGlyphs (CC0 / MIT / ISC; see assets/glyphs/GLYPH-LICENSES.txt).
use gpui::{div, img, px, rgb, IntoElement, ParentElement, RenderImage, Styled};
use smallvec::SmallVec;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Copy)]
pub struct GlyphSpec {
    pub name: &'static str,
    pub png: &'static [u8],
    pub colored: bool,
    pub card_bg: Option<u32>,
    pub card_fg: Option<u32>,
}

fn lookup_spec(name: &str) -> Option<GlyphSpec> {
    match name {
        "amp" => Some(GlyphSpec { name: "amp", png: include_bytes!("../../assets/glyphs/rex_glyph_amp.png"), colored: false, card_bg: Some(0xF04838), card_fg: Some(0xFFFFFF) }),
        "antigravity" => Some(GlyphSpec { name: "antigravity", png: include_bytes!("../../assets/glyphs/rex_glyph_antigravity.png"), colored: false, card_bg: Some(0x3888F8), card_fg: Some(0xFFFFFF) }),
        "apple-container" => Some(GlyphSpec { name: "apple-container", png: include_bytes!("../../assets/glyphs/rex_glyph_apple_container.png"), colored: false, card_bg: Some(0x777B8F), card_fg: Some(0xFFFFFF) }),
        "azure" => Some(GlyphSpec { name: "azure", png: include_bytes!("../../assets/glyphs/rex_glyph_azure.png"), colored: false, card_bg: Some(0x0078D4), card_fg: Some(0xFFFFFF) }),
        "bash" => Some(GlyphSpec { name: "bash", png: include_bytes!("../../assets/glyphs/rex_glyph_bash.png"), colored: false, card_bg: Some(0x4EAA25), card_fg: Some(0xFFFFFF) }),
        "bat" => Some(GlyphSpec { name: "bat", png: include_bytes!("../../assets/glyphs/rex_glyph_bat.png"), colored: false, card_bg: Some(0x31369E), card_fg: Some(0xFFFFFF) }),
        "bazel" => Some(GlyphSpec { name: "bazel", png: include_bytes!("../../assets/glyphs/rex_glyph_bazel.png"), colored: false, card_bg: Some(0x43A047), card_fg: Some(0xFFFFFF) }),
        "boundary" => Some(GlyphSpec { name: "boundary", png: include_bytes!("../../assets/glyphs/rex_glyph_boundary.png"), colored: false, card_bg: Some(0xEC585D), card_fg: Some(0xFFFFFF) }),
        "brew" => Some(GlyphSpec { name: "brew", png: include_bytes!("../../assets/glyphs/rex_glyph_brew.png"), colored: false, card_bg: Some(0xFBB040), card_fg: Some(0x000000) }),
        "browser" => Some(GlyphSpec { name: "browser", png: include_bytes!("../../assets/glyphs/rex_glyph_browser.png"), colored: false, card_bg: Some(0x00A3E0), card_fg: Some(0xFFFFFF) }),
        "btop" => Some(GlyphSpec { name: "btop", png: include_bytes!("../../assets/glyphs/rex_glyph_btop.png"), colored: true, card_bg: Some(0x1E0A08), card_fg: Some(0xFFFFFF) }),
        "buck" => Some(GlyphSpec { name: "buck", png: include_bytes!("../../assets/glyphs/rex_glyph_buck.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0x000000) }),
        "buildkite" => Some(GlyphSpec { name: "buildkite", png: include_bytes!("../../assets/glyphs/rex_glyph_buildkite.png"), colored: false, card_bg: Some(0x14CC80), card_fg: Some(0xFFFFFF) }),
        "bun" => Some(GlyphSpec { name: "bun", png: include_bytes!("../../assets/glyphs/rex_glyph_bun.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "butler" => Some(GlyphSpec { name: "butler", png: include_bytes!("../../assets/glyphs/rex_glyph_butler.png"), colored: false, card_bg: Some(0xFA5C5C), card_fg: Some(0xFFFFFF) }),
        "caffeinate" => Some(GlyphSpec { name: "caffeinate", png: include_bytes!("../../assets/glyphs/rex_glyph_caffeinate.png"), colored: false, card_bg: Some(0x8B5A3C), card_fg: Some(0xFFFFFF) }),
        "clang" => Some(GlyphSpec { name: "clang", png: include_bytes!("../../assets/glyphs/rex_glyph_clang.png"), colored: false, card_bg: Some(0x262D3A), card_fg: Some(0xFFFFFF) }),
        "claude" => Some(GlyphSpec { name: "claude", png: include_bytes!("../../assets/glyphs/rex_glyph_claude.png"), colored: false, card_bg: Some(0xD97757), card_fg: Some(0xFFFFFF) }),
        "cloudflare" => Some(GlyphSpec { name: "cloudflare", png: include_bytes!("../../assets/glyphs/rex_glyph_cloudflare.png"), colored: false, card_bg: Some(0xF38020), card_fg: Some(0xFFFFFF) }),
        "coder" => Some(GlyphSpec { name: "coder", png: include_bytes!("../../assets/glyphs/rex_glyph_coder.png"), colored: false, card_bg: Some(0x090B0B), card_fg: Some(0xFFFFFF) }),
        "codex" => Some(GlyphSpec { name: "codex", png: include_bytes!("../../assets/glyphs/rex_glyph_codex.png"), colored: false, card_bg: Some(0x111111), card_fg: Some(0xFFFFFF) }),
        "consul" => Some(GlyphSpec { name: "consul", png: include_bytes!("../../assets/glyphs/rex_glyph_consul.png"), colored: false, card_bg: Some(0xF24C53), card_fg: Some(0xFFFFFF) }),
        "copilot" => Some(GlyphSpec { name: "copilot", png: include_bytes!("../../assets/glyphs/rex_glyph_copilot.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "crush" => Some(GlyphSpec { name: "crush", png: include_bytes!("../../assets/glyphs/rex_glyph_crush.png"), colored: false, card_bg: Some(0x6B50FF), card_fg: Some(0xFFFFFF) }),
        "cursor" => Some(GlyphSpec { name: "cursor", png: include_bytes!("../../assets/glyphs/rex_glyph_cursor.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "d2" => Some(GlyphSpec { name: "d2", png: include_bytes!("../../assets/glyphs/rex_glyph_d2.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0xFFFFFF) }),
        "dart" => Some(GlyphSpec { name: "dart", png: include_bytes!("../../assets/glyphs/rex_glyph_dart.png"), colored: false, card_bg: Some(0x0175C2), card_fg: Some(0xFFFFFF) }),
        "datadog" => Some(GlyphSpec { name: "datadog", png: include_bytes!("../../assets/glyphs/rex_glyph_datadog.png"), colored: false, card_bg: Some(0x632CA6), card_fg: Some(0xFFFFFF) }),
        "devin" => Some(GlyphSpec { name: "devin", png: include_bytes!("../../assets/glyphs/rex_glyph_devin.png"), colored: false, card_bg: Some(0x20C098), card_fg: Some(0xFFFFFF) }),
        "docker" => Some(GlyphSpec { name: "docker", png: include_bytes!("../../assets/glyphs/rex_glyph_docker.png"), colored: false, card_bg: Some(0x2496ED), card_fg: Some(0xFFFFFF) }),
        "dotnet" => Some(GlyphSpec { name: "dotnet", png: include_bytes!("../../assets/glyphs/rex_glyph_dotnet.png"), colored: false, card_bg: Some(0x512BD4), card_fg: Some(0xFFFFFF) }),
        "droid" => Some(GlyphSpec { name: "droid", png: include_bytes!("../../assets/glyphs/rex_glyph_droid.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "elixir" => Some(GlyphSpec { name: "elixir", png: include_bytes!("../../assets/glyphs/rex_glyph_elixir.png"), colored: false, card_bg: Some(0x8847B9), card_fg: Some(0xFFFFFF) }),
        "emacs" => Some(GlyphSpec { name: "emacs", png: include_bytes!("../../assets/glyphs/rex_glyph_emacs.png"), colored: false, card_bg: Some(0x7F5AB6), card_fg: Some(0xFFFFFF) }),
        "expo" => Some(GlyphSpec { name: "expo", png: include_bytes!("../../assets/glyphs/rex_glyph_expo.png"), colored: false, card_bg: Some(0x1C2024), card_fg: Some(0xFFFFFF) }),
        "fish" => Some(GlyphSpec { name: "fish", png: include_bytes!("../../assets/glyphs/rex_glyph_fish.png"), colored: false, card_bg: Some(0x34C534), card_fg: Some(0xFFFFFF) }),
        "flutter" => Some(GlyphSpec { name: "flutter", png: include_bytes!("../../assets/glyphs/rex_glyph_flutter.png"), colored: false, card_bg: Some(0x02569B), card_fg: Some(0xFFFFFF) }),
        "fx" => Some(GlyphSpec { name: "fx", png: include_bytes!("../../assets/glyphs/rex_glyph_fx.png"), colored: false, card_bg: Some(0x1E1E1E), card_fg: Some(0xF5C542) }),
        "gemini" => Some(GlyphSpec { name: "gemini", png: include_bytes!("../../assets/glyphs/rex_glyph_gemini.png"), colored: false, card_bg: Some(0x8E75B2), card_fg: Some(0xFFFFFF) }),
        "git" => Some(GlyphSpec { name: "git", png: include_bytes!("../../assets/glyphs/rex_glyph_git.png"), colored: false, card_bg: Some(0xF03C2E), card_fg: Some(0xFFFFFF) }),
        "gitchanges" => Some(GlyphSpec { name: "gitchanges", png: include_bytes!("../../assets/glyphs/rex_glyph_gitchanges.png"), colored: false, card_bg: Some(0x3FB950), card_fg: Some(0xFFFFFF) }),
        "github" => Some(GlyphSpec { name: "github", png: include_bytes!("../../assets/glyphs/rex_glyph_github.png"), colored: false, card_bg: Some(0x181717), card_fg: Some(0xFFFFFF) }),
        "gitlab" => Some(GlyphSpec { name: "gitlab", png: include_bytes!("../../assets/glyphs/rex_glyph_gitlab.png"), colored: false, card_bg: Some(0xFC6D26), card_fg: Some(0xFFFFFF) }),
        "gnu" => Some(GlyphSpec { name: "gnu", png: include_bytes!("../../assets/glyphs/rex_glyph_gnu.png"), colored: false, card_bg: Some(0xA42E2B), card_fg: Some(0xFFFFFF) }),
        "go" => Some(GlyphSpec { name: "go", png: include_bytes!("../../assets/glyphs/rex_glyph_go.png"), colored: false, card_bg: Some(0x00ADD8), card_fg: Some(0xFFFFFF) }),
        "grok" => Some(GlyphSpec { name: "grok", png: include_bytes!("../../assets/glyphs/rex_glyph_grok.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "heroku" => Some(GlyphSpec { name: "heroku", png: include_bytes!("../../assets/glyphs/rex_glyph_heroku.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0x000000) }),
        "homey" => Some(GlyphSpec { name: "homey", png: include_bytes!("../../assets/glyphs/rex_glyph_homey.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0xFFFFFF) }),
        "htop" => Some(GlyphSpec { name: "htop", png: include_bytes!("../../assets/glyphs/rex_glyph_htop.png"), colored: false, card_bg: Some(0x009020), card_fg: Some(0xFFFFFF) }),
        "hugging-face" => Some(GlyphSpec { name: "hugging-face", png: include_bytes!("../../assets/glyphs/rex_glyph_hugging_face.png"), colored: false, card_bg: Some(0xFFD21E), card_fg: Some(0x000000) }),
        "hunk" => Some(GlyphSpec { name: "hunk", png: include_bytes!("../../assets/glyphs/rex_glyph_hunk.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "hx" => Some(GlyphSpec { name: "hx", png: include_bytes!("../../assets/glyphs/rex_glyph_hx.png"), colored: false, card_bg: Some(0x281733), card_fg: Some(0xFFFFFF) }),
        "inspector" => Some(GlyphSpec { name: "inspector", png: include_bytes!("../../assets/glyphs/rex_glyph_inspector.png"), colored: false, card_bg: Some(0x366FFF), card_fg: Some(0xFFFFFF) }),
        "jj" => Some(GlyphSpec { name: "jj", png: include_bytes!("../../assets/glyphs/rex_glyph_jj.png"), colored: true, card_bg: Some(0xA9BEDD), card_fg: Some(0xFFFFFF) }),
        "jupyter" => Some(GlyphSpec { name: "jupyter", png: include_bytes!("../../assets/glyphs/rex_glyph_jupyter.png"), colored: false, card_bg: Some(0xF37626), card_fg: Some(0xFFFFFF) }),
        "k9s" => Some(GlyphSpec { name: "k9s", png: include_bytes!("../../assets/glyphs/rex_glyph_k9s.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0xFFFFFF) }),
        "kakoune" => Some(GlyphSpec { name: "kakoune", png: include_bytes!("../../assets/glyphs/rex_glyph_kakoune.png"), colored: true, card_bg: Some(0x1E1E1E), card_fg: Some(0xFFFFFF) }),
        "kiro" => Some(GlyphSpec { name: "kiro", png: include_bytes!("../../assets/glyphs/rex_glyph_kiro.png"), colored: false, card_bg: Some(0x9040F8), card_fg: Some(0xFFFFFF) }),
        "kube" => Some(GlyphSpec { name: "kube", png: include_bytes!("../../assets/glyphs/rex_glyph_kube.png"), colored: false, card_bg: Some(0x326CE5), card_fg: Some(0xFFFFFF) }),
        "llama-cpp" => Some(GlyphSpec { name: "llama-cpp", png: include_bytes!("../../assets/glyphs/rex_glyph_llama_cpp.png"), colored: false, card_bg: Some(0x1F1F1F), card_fg: Some(0xFFFFFF) }),
        "log" => Some(GlyphSpec { name: "log", png: include_bytes!("../../assets/glyphs/rex_glyph_log.png"), colored: false, card_bg: Some(0x5B6770), card_fg: Some(0xFFFFFF) }),
        "mastra" => Some(GlyphSpec { name: "mastra", png: include_bytes!("../../assets/glyphs/rex_glyph_mastra.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "meta" => Some(GlyphSpec { name: "meta", png: include_bytes!("../../assets/glyphs/rex_glyph_meta.png"), colored: false, card_bg: Some(0x0467DF), card_fg: Some(0xFFFFFF) }),
        "minimal" => Some(GlyphSpec { name: "minimal", png: include_bytes!("../../assets/glyphs/rex_glyph_minimal.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "mistral" => Some(GlyphSpec { name: "mistral", png: include_bytes!("../../assets/glyphs/rex_glyph_mistral.png"), colored: false, card_bg: Some(0xFA520F), card_fg: Some(0xFFFFFF) }),
        "modal" => Some(GlyphSpec { name: "modal", png: include_bytes!("../../assets/glyphs/rex_glyph_modal.png"), colored: false, card_bg: Some(0x7FEE64), card_fg: Some(0x000000) }),
        "mole" => Some(GlyphSpec { name: "mole", png: include_bytes!("../../assets/glyphs/rex_glyph_mole.png"), colored: false, card_bg: Some(0x8B6F47), card_fg: Some(0xFFFFFF) }),
        "moon" => Some(GlyphSpec { name: "moon", png: include_bytes!("../../assets/glyphs/rex_glyph_moon.png"), colored: false, card_bg: Some(0x6F53F3), card_fg: Some(0xFFFFFF) }),
        "neovim" => Some(GlyphSpec { name: "neovim", png: include_bytes!("../../assets/glyphs/rex_glyph_neovim.png"), colored: false, card_bg: Some(0x57A143), card_fg: Some(0xFFFFFF) }),
        "nextflow" => Some(GlyphSpec { name: "nextflow", png: include_bytes!("../../assets/glyphs/rex_glyph_nextflow.png"), colored: false, card_bg: Some(0x0DC09D), card_fg: Some(0xFFFFFF) }),
        "nix" => Some(GlyphSpec { name: "nix", png: include_bytes!("../../assets/glyphs/rex_glyph_nix.png"), colored: false, card_bg: Some(0x5277C3), card_fg: Some(0xFFFFFF) }),
        "node" => Some(GlyphSpec { name: "node", png: include_bytes!("../../assets/glyphs/rex_glyph_node.png"), colored: false, card_bg: Some(0x5FA04E), card_fg: Some(0xFFFFFF) }),
        "nomad" => Some(GlyphSpec { name: "nomad", png: include_bytes!("../../assets/glyphs/rex_glyph_nomad.png"), colored: false, card_bg: Some(0x00CA8E), card_fg: Some(0xFFFFFF) }),
        "nushell" => Some(GlyphSpec { name: "nushell", png: include_bytes!("../../assets/glyphs/rex_glyph_nushell.png"), colored: false, card_bg: Some(0x4E9A06), card_fg: Some(0xFFFFFF) }),
        "ollama" => Some(GlyphSpec { name: "ollama", png: include_bytes!("../../assets/glyphs/rex_glyph_ollama.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "openclaw" => Some(GlyphSpec { name: "openclaw", png: include_bytes!("../../assets/glyphs/rex_glyph_openclaw.png"), colored: false, card_bg: Some(0xC83030), card_fg: Some(0xFFFFFF) }),
        "opencode" => Some(GlyphSpec { name: "opencode", png: include_bytes!("../../assets/glyphs/rex_glyph_opencode.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "oxide" => Some(GlyphSpec { name: "oxide", png: include_bytes!("../../assets/glyphs/rex_glyph_oxide.png"), colored: false, card_bg: Some(0x48D597), card_fg: Some(0x0B1F14) }),
        "packer" => Some(GlyphSpec { name: "packer", png: include_bytes!("../../assets/glyphs/rex_glyph_packer.png"), colored: false, card_bg: Some(0x02A8EF), card_fg: Some(0xFFFFFF) }),
        "php" => Some(GlyphSpec { name: "php", png: include_bytes!("../../assets/glyphs/rex_glyph_php.png"), colored: false, card_bg: Some(0x777BB4), card_fg: Some(0xFFFFFF) }),
        "pi" => Some(GlyphSpec { name: "pi", png: include_bytes!("../../assets/glyphs/rex_glyph_pi.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "pnpm" => Some(GlyphSpec { name: "pnpm", png: include_bytes!("../../assets/glyphs/rex_glyph_pnpm.png"), colored: false, card_bg: Some(0xF69220), card_fg: Some(0xFFFFFF) }),
        "podman" => Some(GlyphSpec { name: "podman", png: include_bytes!("../../assets/glyphs/rex_glyph_podman.png"), colored: false, card_bg: Some(0x892CA0), card_fg: Some(0xFFFFFF) }),
        "poolside-icon" => Some(GlyphSpec { name: "poolside-icon", png: include_bytes!("../../assets/glyphs/rex_glyph_poolside_icon.png"), colored: false, card_bg: Some(0x111111), card_fg: Some(0xFFFFFF) }),
        "postgres" => Some(GlyphSpec { name: "postgres", png: include_bytes!("../../assets/glyphs/rex_glyph_postgres.png"), colored: false, card_bg: Some(0x4169E1), card_fg: Some(0xFFFFFF) }),
        "prime-agent" => Some(GlyphSpec { name: "prime-agent", png: include_bytes!("../../assets/glyphs/rex_glyph_prime_agent.png"), colored: false, card_bg: Some(0x111111), card_fg: Some(0xFFFFFF) }),
        "proto" => Some(GlyphSpec { name: "proto", png: include_bytes!("../../assets/glyphs/rex_glyph_proto.png"), colored: false, card_bg: Some(0x6F53F3), card_fg: Some(0xFFFFFF) }),
        "proton-drive" => Some(GlyphSpec { name: "proton-drive", png: include_bytes!("../../assets/glyphs/rex_glyph_proton_drive.png"), colored: false, card_bg: Some(0xEB508D), card_fg: Some(0xFFFFFF) }),
        "proton-pass" => Some(GlyphSpec { name: "proton-pass", png: include_bytes!("../../assets/glyphs/rex_glyph_proton_pass.png"), colored: false, card_bg: Some(0x6D4AFF), card_fg: Some(0xFFFFFF) }),
        "python" => Some(GlyphSpec { name: "python", png: include_bytes!("../../assets/glyphs/rex_glyph_python.png"), colored: false, card_bg: Some(0x3776AB), card_fg: Some(0xFFFFFF) }),
        "railway" => Some(GlyphSpec { name: "railway", png: include_bytes!("../../assets/glyphs/rex_glyph_railway.png"), colored: false, card_bg: Some(0x0B0D0E), card_fg: Some(0xFFFFFF) }),
        "rclone" => Some(GlyphSpec { name: "rclone", png: include_bytes!("../../assets/glyphs/rex_glyph_rclone.png"), colored: false, card_bg: Some(0x3F79AD), card_fg: Some(0xFFFFFF) }),
        "render" => Some(GlyphSpec { name: "render", png: include_bytes!("../../assets/glyphs/rex_glyph_render.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "rex" => Some(GlyphSpec { name: "rex", png: include_bytes!("../../assets/glyphs/rex_glyph_rex.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "ruby" => Some(GlyphSpec { name: "ruby", png: include_bytes!("../../assets/glyphs/rex_glyph_ruby.png"), colored: false, card_bg: Some(0xCC342D), card_fg: Some(0xFFFFFF) }),
        "rust" => Some(GlyphSpec { name: "rust", png: include_bytes!("../../assets/glyphs/rex_glyph_rust.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "sanity" => Some(GlyphSpec { name: "sanity", png: include_bytes!("../../assets/glyphs/rex_glyph_sanity.png"), colored: false, card_bg: Some(0x0D0E12), card_fg: Some(0xFFFFFF) }),
        "shopify" => Some(GlyphSpec { name: "shopify", png: include_bytes!("../../assets/glyphs/rex_glyph_shopify.png"), colored: false, card_bg: Some(0x7AB55C), card_fg: Some(0xFFFFFF) }),
        "sleep" => Some(GlyphSpec { name: "sleep", png: include_bytes!("../../assets/glyphs/rex_glyph_sleep.png"), colored: false, card_bg: Some(0x3C3F8F), card_fg: Some(0xFFFFFF) }),
        "sqlite" => Some(GlyphSpec { name: "sqlite", png: include_bytes!("../../assets/glyphs/rex_glyph_sqlite.png"), colored: false, card_bg: Some(0x003B57), card_fg: Some(0xFFFFFF) }),
        "stripe" => Some(GlyphSpec { name: "stripe", png: include_bytes!("../../assets/glyphs/rex_glyph_stripe.png"), colored: false, card_bg: Some(0x635BFF), card_fg: Some(0xFFFFFF) }),
        "swift" => Some(GlyphSpec { name: "swift", png: include_bytes!("../../assets/glyphs/rex_glyph_swift.png"), colored: false, card_bg: Some(0xF05138), card_fg: Some(0xFFFFFF) }),
        "tailscale" => Some(GlyphSpec { name: "tailscale", png: include_bytes!("../../assets/glyphs/rex_glyph_tailscale.png"), colored: false, card_bg: Some(0x242424), card_fg: Some(0xFFFFFF) }),
        "task" => Some(GlyphSpec { name: "task", png: include_bytes!("../../assets/glyphs/rex_glyph_task.png"), colored: false, card_bg: Some(0x29BEB0), card_fg: Some(0xFFFFFF) }),
        "terminal" => Some(GlyphSpec { name: "terminal", png: include_bytes!("../../assets/glyphs/rex_glyph_terminal.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0xFFFFFF) }),
        "terraform" => Some(GlyphSpec { name: "terraform", png: include_bytes!("../../assets/glyphs/rex_glyph_terraform.png"), colored: false, card_bg: Some(0x844FBA), card_fg: Some(0xFFFFFF) }),
        "top" => Some(GlyphSpec { name: "top", png: include_bytes!("../../assets/glyphs/rex_glyph_top.png"), colored: false, card_bg: Some(0x2B2D31), card_fg: Some(0x98E491) }),
        "uv" => Some(GlyphSpec { name: "uv", png: include_bytes!("../../assets/glyphs/rex_glyph_uv.png"), colored: false, card_bg: Some(0xDE5FE9), card_fg: Some(0xFFFFFF) }),
        "vagrant" => Some(GlyphSpec { name: "vagrant", png: include_bytes!("../../assets/glyphs/rex_glyph_vagrant.png"), colored: false, card_bg: Some(0x1868F2), card_fg: Some(0xFFFFFF) }),
        "vakna" => Some(GlyphSpec { name: "vakna", png: include_bytes!("../../assets/glyphs/rex_glyph_vakna.png"), colored: false, card_bg: Some(0xF59E0B), card_fg: Some(0xFFFFFF) }),
        "vault" => Some(GlyphSpec { name: "vault", png: include_bytes!("../../assets/glyphs/rex_glyph_vault.png"), colored: false, card_bg: Some(0xFFEC6E), card_fg: Some(0x000000) }),
        "vercel" => Some(GlyphSpec { name: "vercel", png: include_bytes!("../../assets/glyphs/rex_glyph_vercel.png"), colored: false, card_bg: Some(0x000000), card_fg: Some(0xFFFFFF) }),
        "vim" => Some(GlyphSpec { name: "vim", png: include_bytes!("../../assets/glyphs/rex_glyph_vim.png"), colored: false, card_bg: Some(0x019733), card_fg: Some(0xFFFFFF) }),
        "vite" => Some(GlyphSpec { name: "vite", png: include_bytes!("../../assets/glyphs/rex_glyph_vite.png"), colored: false, card_bg: Some(0x9135FF), card_fg: Some(0xFFFFFF) }),
        "vite-plus" => Some(GlyphSpec { name: "vite-plus", png: include_bytes!("../../assets/glyphs/rex_glyph_vite_plus.png"), colored: false, card_bg: Some(0x9135FF), card_fg: Some(0xFFFFFF) }),
        "waypoint" => Some(GlyphSpec { name: "waypoint", png: include_bytes!("../../assets/glyphs/rex_glyph_waypoint.png"), colored: true, card_bg: Some(0xFFFFFF), card_fg: Some(0x000000) }),
        "yazi" => Some(GlyphSpec { name: "yazi", png: include_bytes!("../../assets/glyphs/rex_glyph_yazi.png"), colored: true, card_bg: Some(0x1E1E1E), card_fg: Some(0xFFFFFF) }),
        "zig" => Some(GlyphSpec { name: "zig", png: include_bytes!("../../assets/glyphs/rex_glyph_zig.png"), colored: false, card_bg: Some(0xF7A41D), card_fg: Some(0x000000) }),
        "zsh" => Some(GlyphSpec { name: "zsh", png: include_bytes!("../../assets/glyphs/rex_glyph_zsh.png"), colored: false, card_bg: Some(0xF15A24), card_fg: Some(0xFFFFFF) }),
        _ => None,
    }
}

const SHELLS: &[&str] = &[
    "zsh", "bash", "fish", "sh", "ash", "nu", "nushell", "dash", "ksh", "tcsh", "login", "pwsh", "powershell", "elvish", "xonsh", "cmd",
];

/// Resolve a process/agent name into its canonical Rex glyph name (None = unknown program).
pub fn resolve_glyph_name(program: &str) -> Option<&'static str> {
    let p = program.trim().to_ascii_lowercase();
    if p.is_empty() {
        return None;
    }
    if SHELLS.contains(&p.as_str()) {
        return Some("terminal");
    }
    if p.starts_with("claude") {
        return Some("claude");
    }
    if p.starts_with("python") {
        return Some("python");
    }
    let aliased = match p.as_str() {
        "claude-code" => "claude",
        "nvim" => "neovim",
        "vi" => "vim",
        "helix" => "hx",
        "kak" => "kakoune",
        "ipython" => "python",
        "npm" => "node",
        "npx" => "node",
        "deno" => "node",
        "bunx" => "bun",
        "lazygit" => "git",
        "tig" => "git",
        "gh" => "github",
        "glab" => "gitlab",
        "lazydocker" => "docker",
        "kubectl" => "kube",
        "cargo" => "rust",
        "rustc" => "rust",
        "irb" => "ruby",
        "iex" => "elixir",
        "mix" => "elixir",
        "uvx" => "uv",
        "sqlite3" => "sqlite",
        "psql" => "postgres",
        "wrangler" => "cloudflare",
        "cursor-agent" => "cursor",
        "kiro-cli" => "kiro",
        "buck2" => "buck",
        "tofu" => "terraform",
        "delta" => "hunk",
        "diff" => "hunk",
        "tail" => "log",
        "less" => "log",
        "glances" => "top",
        other => other,
    };
    lookup_spec(aliased).map(|s| s.name)
}

fn cached_glyph_image(spec: GlyphSpec, tint_rgb: u32) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<HashMap<(&'static str, u32), Arc<RenderImage>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let tint_key = if spec.colored { 0xFFFF_FFFF } else { tint_rgb };
    if let Ok(map) = cache.lock() {
        if let Some(hit) = map.get(&(spec.name, tint_key)) {
            return Some(hit.clone());
        }
    }
    let decoded = image::load_from_memory_with_format(spec.png, image::ImageFormat::Png).ok()?.to_rgba8();
    let (w, h) = decoded.dimensions();
    let mut pixels = decoded.into_raw();
    let tr = ((tint_rgb >> 16) & 0xFF) as u32;
    let tg = ((tint_rgb >> 8) & 0xFF) as u32;
    let tb = (tint_rgb & 0xFF) as u32;
    // Convert RGBA -> BGRA (GPUI RenderImage pixel order) and apply SrcIn tint for monochrome template glyphs
    for px in pixels.chunks_exact_mut(4) {
        let a = px[3];
        if spec.colored {
            px.swap(0, 2);
        } else {
            px[0] = tb as u8;
            px[1] = tg as u8;
            px[2] = tr as u8;
            px[3] = a;
        }
    }
    let buf = image::RgbaImage::from_raw(w, h, pixels)?;
    let ri = Arc::new(RenderImage::new(SmallVec::from_elem(image::Frame::new(buf), 1)));
    if let Ok(mut map) = cache.lock() {
        map.insert((spec.name, tint_key), ri.clone());
    }
    Some(ri)
}

/// Render a single Rex brand program icon card (e.g. Claude orange, Antigravity blue, Neovim green, etc.).
pub fn rex_program_icon(
    program: &str,
    size_px: f32,
    plain_tile_bg: u32,
    plain_tile_fg: u32,
) -> impl IntoElement {
    let resolved = resolve_glyph_name(program);
    let terminal_spec = lookup_spec("terminal").unwrap();
    let (spec, bg, fg) = match resolved.and_then(lookup_spec) {
        Some(s) => (
            s,
            s.card_bg.unwrap_or(plain_tile_bg),
            s.card_fg.unwrap_or(plain_tile_fg),
        ),
        None => (terminal_spec, plain_tile_bg, plain_tile_fg),
    };
    let glyph_px = (size_px * 0.68).round();
    let radius = (size_px * 0.27).max(3.5);
    let mut tile = div()
        .w(px(size_px))
        .h(px(size_px))
        .rounded(px(radius))
        .bg(rgb(bg))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0();
    if let Some(ri) = cached_glyph_image(spec, fg) {
        tile = tile.child(img(ri).w(px(glyph_px)).h(px(glyph_px)));
    }
    tile
}

/// Render stacked Rex icons for a tab (or session) containing multiple panes.
/// Shows up to 4 overlapping rounded-square brand cards separated by a crisp ring.
/// When `fill_duplicates` is true (e.g. for multi-pane tabs), 2–4 panes running the same
/// program still render 2–4 stacked cards so the stack visibly reflects pane count.
pub fn rex_stacked_icons(
    programs: &[String],
    size_px: f32,
    ring_bg: u32,
    plain_tile_bg: u32,
    plain_tile_fg: u32,
    fill_duplicates: bool,
) -> impl IntoElement {
    const MAX_STACK: usize = 4;
    // Preserve order of panes (primary/focused first); prefer distinct icons up to 4
    let mut picked: Vec<String> = Vec::new();
    let mut seen_keys: Vec<Option<&'static str>> = Vec::new();
    let mut leftovers: Vec<String> = Vec::new();
    for p in programs {
        let key = resolve_glyph_name(p);
        if !seen_keys.contains(&key) {
            seen_keys.push(key);
            picked.push(p.clone());
            if picked.len() == MAX_STACK {
                break;
            }
        } else {
            leftovers.push(p.clone());
        }
    }
    if fill_duplicates {
        for p in leftovers {
            if picked.len() >= MAX_STACK {
                break;
            }
            picked.push(p);
        }
    }
    if picked.is_empty() {
        picked.push(String::new());
    }

    if picked.len() == 1 {
        return div()
            .flex_shrink_0()
            .child(rex_program_icon(&picked[0], size_px, plain_tile_bg, plain_tile_fg));
    }

    let step = (size_px * 0.44).round();
    let ring = 1.5f32;
    let outer = size_px + ring * 2.0;
    let total_w = outer + step * (picked.len() - 1) as f32;
    let radius = (size_px * 0.27 + ring).max(4.5);

    // Draw back-to-front so the primary (leftmost) icon sits cleanly on top
    let mut stack = div()
        .relative()
        .w(px(total_w))
        .h(px(outer))
        .flex_shrink_0();
    for idx in (0..picked.len()).rev() {
        let left = idx as f32 * step;
        stack = stack.child(
            div()
                .absolute()
                .top(px(0.0))
                .left(px(left))
                .w(px(outer))
                .h(px(outer))
                .rounded(px(radius))
                .bg(rgb(ring_bg))
                .flex()
                .items_center()
                .justify_center()
                .child(rex_program_icon(&picked[idx], size_px, plain_tile_bg, plain_tile_fg)),
        );
    }
    stack
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_and_decodes_major_agent_and_process_glyphs() {
        assert_eq!(resolve_glyph_name("claude-code"), Some("claude"));
        assert_eq!(resolve_glyph_name("antigravity"), Some("antigravity"));
        assert_eq!(resolve_glyph_name("opencode"), Some("opencode"));
        assert_eq!(resolve_glyph_name("codex"), Some("codex"));
        assert_eq!(resolve_glyph_name("gemini"), Some("gemini"));
        assert_eq!(resolve_glyph_name("nvim"), Some("neovim"));
        assert_eq!(resolve_glyph_name("cargo"), Some("rust"));
        assert_eq!(resolve_glyph_name("zsh"), Some("terminal"));
        assert_eq!(resolve_glyph_name("unknown-tool-xyz"), None);
        for name in ["claude", "antigravity", "opencode", "codex", "gemini", "neovim", "node", "python", "rust", "terminal", "btop", "docker"] {
            let spec = lookup_spec(name).expect(name);
            assert!(cached_glyph_image(spec, spec.card_fg.unwrap_or(0xFFFFFF)).is_some(), "failed to decode {name}");
        }
    }
}
