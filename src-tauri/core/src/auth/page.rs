//! The HTML page the browser shows after an OAuth redirect (`renderOAuthResultPage`).

pub fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn render_oauth_result_page(ok: bool, title: &str, message: &str) -> String {
    let safe_title = escape_html(title);
    let safe_message = escape_html(message);
    let accent_rule = if ok { "#3b7a4b" } else { "#c2412d" };
    format!(
        r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{safe_title} — Liner Notes</title>
  <style>
    :root {{
      --desk: #a8c8bb;
      --paper: #f8f5ee;
      --ink: #2a2420;
      --soft: #4a423b;
      --dot: rgba(42, 36, 32, 0.07);
      --shadow: rgba(42, 36, 32, 0.85);
    }}
    @media (prefers-color-scheme: dark) {{
      :root {{
        --desk: #171a18;
        --paper: #22201c;
        --ink: #ebe4d6;
        --soft: #c5bdb0;
        --dot: rgba(235, 228, 214, 0.05);
        --shadow: rgba(0, 0, 0, 0.72);
      }}
    }}
    body {{
      margin: 0;
      min-height: 100vh;
      display: grid;
      place-items: center;
      padding: 20px;
      background:
        radial-gradient(var(--dot) 1px, transparent 0),
        var(--desk);
      background-size: 14px 14px, 100% 100%;
      color: var(--ink);
      font-family: "Iowan Old Style", Georgia, serif;
    }}
    .card {{
      max-width: 400px;
      width: 100%;
      background: var(--paper);
      border: 2px solid var(--ink);
      border-radius: 10px 14px 12px 11px;
      box-shadow: 4px 5px 0 var(--shadow);
      padding: 22px 24px 24px;
    }}
    .brand {{
      font-size: 13px;
      font-style: italic;
      opacity: 0.68;
      margin-bottom: 10px;
    }}
    h1 {{
      margin: 0 0 12px;
      padding-bottom: 10px;
      border-bottom: 1.75px solid {accent_rule};
      font-size: 20px;
      line-height: 1.25;
    }}
    p {{
      margin: 0;
      font-family: -apple-system, BlinkMacSystemFont, sans-serif;
      font-size: 14px;
      line-height: 1.6;
      color: var(--soft);
    }}
  </style>
</head>
<body>
  <main class="card">
    <div class="brand">Liner Notes</div>
    <h1>{safe_title}</h1>
    <p>{safe_message}</p>
  </main>
</body>
</html>"##
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_oauth_html() {
        let html = render_oauth_result_page(
            false,
            "Sign-in <script>alert(1)</script>",
            r#"Error: "bad" & <img src=x onerror=alert(1)>"#,
        );
        assert!(!html.contains("<script>"));
        assert!(!html.contains("<img"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("#c2412d"));
        assert_eq!(
            escape_html(r#""a" & <b'>"#),
            "&quot;a&quot; &amp; &lt;b&#39;&gt;"
        );
    }
}
