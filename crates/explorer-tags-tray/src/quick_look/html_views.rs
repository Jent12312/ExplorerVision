use pulldown_cmark::{html, Options, Parser};

use super::pagination::CsvPageResult;
use super::{DocBlockData, DocBlockKind, HighlightLineData};

pub fn encode_url_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn theme_vars_css(dark_mode: bool, accent_hex: &str) -> String {
    let (bg, card, border, text, muted, code_bg, zebra) = if dark_mode {
        (
            "#0d0d12", "#15151d", "#262633", "#f4f4f7", "#858598", "#111118", "#13131b",
        )
    } else {
        (
            "#f5f6fa", "#ffffff", "#e2e5ed", "#0c0c12", "#6b6e7d", "#f1f3f8", "#f8f9fc",
        )
    };
    format!(
        ":root {{ --bg: {bg}; --card: {card}; --border: {border}; --text: {text}; --muted: {muted}; --code-bg: {code_bg}; --zebra: {zebra}; --accent: {accent_hex}; --accent-soft: color-mix(in srgb, {accent_hex} 14%, transparent); color-scheme: {scheme}; }}",
        scheme = if dark_mode { "dark" } else { "light" }
    )
}

fn base_scrollbar_css() -> &'static str {
    r#"
    * { box-sizing: border-box; }
    html, body { margin: 0; padding: 0; background: var(--bg); color: var(--text); font-family: "Segoe UI Variable", "Segoe UI", -apple-system, BlinkMacSystemFont, sans-serif; overflow-x: hidden; }
    ::-webkit-scrollbar { width: 8px; height: 8px; }
    ::-webkit-scrollbar-track { background: transparent; }
    ::-webkit-scrollbar-thumb { background: rgba(128,128,140,0.35); border-radius: 4px; }
    ::-webkit-scrollbar-thumb:hover { background: rgba(128,128,140,0.55); }
    "#
}

fn sanitize_and_rewrite_markdown_html(raw: &str) -> String {
    let mut cleaned = strip_tag_block(raw, "script");
    cleaned = strip_tag_block(&cleaned, "iframe");
    cleaned = cleaned.replace('\u{2022}', "-");
    rewrite_relative_img_srcs(&cleaned)
}

fn strip_tag_block(html: &str, tag: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let lower = html.to_lowercase();
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut pos = 0usize;

    while let Some(rel_start) = lower[pos..].find(&open_pat) {
        let abs_start = pos + rel_start;
        out.push_str(&html[pos..abs_start]);
        if let Some(rel_end) = lower[abs_start..].find(&close_pat) {
            pos = abs_start + rel_end + close_pat.len();
        } else if let Some(gt) = lower[abs_start..].find('>') {
            pos = abs_start + gt + 1;
        } else {
            pos = html.len();
            break;
        }
    }
    out.push_str(&html[pos..]);
    out
}

fn rewrite_relative_img_srcs(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut pos = 0usize;
    let lower = html.to_lowercase();

    while let Some(rel) = lower[pos..].find("src=\"") {
        let abs = pos + rel + 5;
        out.push_str(&html[pos..abs]);
        if let Some(end_q) = html[abs..].find('"') {
            let val = &html[abs..abs + end_q];
            let v_low = val.trim().to_lowercase();
            if v_low.starts_with("http://")
                || v_low.starts_with("https://")
                || v_low.starts_with("data:")
            {
                out.push_str(val);
            } else {
                let rel_clean = val.trim().trim_start_matches("./").trim_start_matches('/');
                out.push_str("https://ql-local.assets/");
                out.push_str(rel_clean);
            }
            pos = abs + end_q;
        } else {
            pos = abs;
            break;
        }
    }
    out.push_str(&html[pos..]);
    out
}

pub fn render_markdown_html(markdown: &str, dark_mode: bool, accent_hex: &str) -> String {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_FOOTNOTES);

    let parser = Parser::new_ext(markdown, opts);
    let mut body = String::new();
    html::push_html(&mut body, parser);
    let safe_body = sanitize_and_rewrite_markdown_html(&body);

    let vars = theme_vars_css(dark_mode, accent_hex);
    let base = base_scrollbar_css();

    format!(
        r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src https://ql-local.assets https: data:; style-src 'unsafe-inline';">
<style>
{vars}
{base}
.md-body {{ max-width: 900px; margin: 0 auto; padding: 24px 28px 40px 28px; font-size: 14px; line-height: 1.65; overflow-wrap: anywhere; }}
.md-body h1, .md-body h2, .md-body h3, .md-body h4 {{ margin: 20px 0 10px 0; font-weight: 600; line-height: 1.3; color: var(--text); }}
.md-body h1 {{ font-size: 24px; padding-bottom: 8px; border-bottom: 1px solid var(--border); }}
.md-body h2 {{ font-size: 19px; padding-bottom: 6px; border-bottom: 1px solid var(--border); }}
.md-body h3 {{ font-size: 16px; }}
.md-body p {{ margin: 0 0 12px 0; }}
.md-body a {{ color: var(--accent); text-decoration: none; }}
.md-body a:hover {{ text-decoration: underline; }}
.md-body ul, .md-body ol {{ margin: 0 0 12px 0; padding-left: 22px; }}
.md-body li {{ margin: 4px 0; }}
.md-body blockquote {{ margin: 12px 0; padding: 8px 14px; border-left: 3px solid var(--accent); background: var(--card); border-radius: 0 6px 6px 0; color: var(--muted); }}
.md-body code {{ font-family: "Cascadia Code", Consolas, monospace; font-size: 12.5px; padding: 2px 5px; border-radius: 4px; background: var(--code-bg); border: 1px solid var(--border); }}
.md-body pre {{ margin: 12px 0; padding: 12px 14px; border-radius: 8px; background: var(--code-bg); border: 1px solid var(--border); overflow-x: auto; }}
.md-body pre code {{ padding: 0; border: none; background: transparent; font-size: 12.5px; line-height: 1.5; }}
.md-body table {{ width: 100%; border-collapse: collapse; margin: 14px 0; display: block; overflow-x: auto; }}
.md-body th, .md-body td {{ border: 1px solid var(--border); padding: 7px 11px; text-align: left; font-size: 13px; }}
.md-body th {{ background: var(--card); font-weight: 600; }}
.md-body tr:nth-child(even) td {{ background: var(--zebra); }}
.md-body img {{ max-width: 100%; height: auto; border-radius: 6px; }}
.md-body hr {{ border: none; border-top: 1px solid var(--border); margin: 18px 0; }}
</style>
</head>
<body>
<article class="md-body">{safe_body}</article>
</body>
</html>"#
    )
}

pub fn render_code_page_html(
    lines: &[HighlightLineData],
    language: &str,
    stats: &str,
    page_index: usize,
    page_count: usize,
    dark_mode: bool,
    accent_hex: &str,
) -> String {
    let vars = theme_vars_css(dark_mode, accent_hex);
    let base = base_scrollbar_css();

    let mut rows_html = String::with_capacity(lines.len() * 96);
    for line in lines {
        rows_html.push_str("<tr><td class=\"ln\">");
        rows_html.push_str(&line.line_number.to_string());
        rows_html.push_str("</td><td class=\"cd\">");
        if line.spans.is_empty() {
            rows_html.push(' ');
        } else {
            for span in &line.spans {
                let [r, g, b] = span.color_rgb;
                rows_html.push_str(&format!(
                    "<span style=\"color:#{r:02x}{g:02x}{b:02x}\">{}</span>",
                    escape_html(&span.text)
                ));
            }
        }
        rows_html.push_str("</td></tr>\n");
    }

    let page_badge = if page_count > 1 {
        format!(" / Стр. {} из {}", page_index + 1, page_count)
    } else {
        String::new()
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline';">
<style>
{vars}
{base}
body {{ display: flex; flex-direction: column; height: 100vh; }}
.code-wrap {{ flex: 1; overflow: auto; background: #0d0d12; padding: 8px 0; }}
table.code {{ width: 100%; border-collapse: collapse; font-family: "Cascadia Code", Consolas, monospace; font-size: 12.5px; line-height: 20px; }}
table.code tr:hover {{ background: rgba(255,255,255,0.03); }}
td.ln {{ width: 48px; min-width: 48px; padding: 0 10px 0 8px; text-align: right; color: #525264; border-right: 1px solid #22222d; user-select: none; vertical-align: top; }}
td.cd {{ padding: 0 14px 0 12px; white-space: pre; color: #e4e4e7; }}
.footer {{ height: 26px; min-height: 26px; display: flex; align-items: center; justify-content: space-between; padding: 0 12px; background: var(--card); border-top: 1px solid var(--border); color: var(--muted); font-size: 11px; }}
</style>
</head>
<body>
<div class="code-wrap">
<table class="code"><tbody>{rows_html}</tbody></table>
</div>
<div class="footer"><span>{lang}</span><span>{stats}{page_badge}</span></div>
</body>
</html>"#,
        lang = escape_html(language),
        stats = escape_html(stats),
        page_badge = escape_html(&page_badge)
    )
}

pub fn render_csv_page_html(
    page: &CsvPageResult,
    dark_mode: bool,
    accent_hex: &str,
) -> String {
    let vars = theme_vars_css(dark_mode, accent_hex);
    let base = base_scrollbar_css();

    let mut thead = String::from("<tr><th class=\"rn\">#</th>");
    for (idx, h) in page.headers.iter().enumerate() {
        thead.push_str(&format!(
            "<th data-col=\"{idx}\">{}</th>",
            escape_html(h)
        ));
    }
    thead.push_str("</tr>");

    let mut tbody = String::with_capacity(page.rows.len() * 128);
    for (r_offset, row) in page.rows.iter().enumerate() {
        let row_num = page.start_row + r_offset;
        tbody.push_str(&format!("<tr><td class=\"rn\">{row_num}</td>"));
        for col_idx in 0..page.column_count {
            let cell = row.get(col_idx).map(|s| s.as_str()).unwrap_or("");
            let is_num = !cell.is_empty() && cell.trim().parse::<f64>().is_ok();
            let cls = if is_num { " class=\"num\"" } else { "" };
            tbody.push_str(&format!("<td{cls}>{}</td>", escape_html(cell)));
        }
        tbody.push_str("</tr>\n");
    }

    let cap_note = if page.truncated_at_cap {
        " (ограничено 32 МБ)"
    } else {
        ""
    };
    let footer_right = format!(
        "{} / {} строк / {} колонок / Стр. {} из {}{}",
        page.delimiter_label,
        page.total_rows,
        page.column_count,
        page.page_index + 1,
        page.page_count,
        cap_note
    );

    format!(
        r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline';">
<style>
{vars}
{base}
body {{ display: flex; flex-direction: column; height: 100vh; }}
.tbl-wrap {{ flex: 1; overflow: auto; background: var(--bg); }}
table.csv {{ width: 100%; border-collapse: collapse; font-size: 12.5px; font-family: "Segoe UI Variable", "Segoe UI", sans-serif; }}
table.csv th {{ position: sticky; top: 0; z-index: 2; background: var(--card); color: var(--text); font-weight: 600; text-align: left; padding: 8px 10px; border-bottom: 1px solid var(--border); border-right: 1px solid var(--border); cursor: pointer; white-space: nowrap; user-select: none; }}
table.csv th:hover {{ color: var(--accent); }}
table.csv td {{ padding: 6px 10px; border-bottom: 1px solid var(--border); border-right: 1px solid var(--border); white-space: nowrap; max-width: 340px; overflow: hidden; text-overflow: ellipsis; }}
table.csv td.num {{ text-align: right; font-variant-numeric: tabular-nums; }}
table.csv th.rn, table.csv td.rn {{ width: 48px; min-width: 48px; text-align: right; color: var(--muted); user-select: none; font-variant-numeric: tabular-nums; background: var(--card); }}
table.csv tbody tr:nth-child(even) {{ background: var(--zebra); }}
table.csv tbody tr:hover {{ background: var(--accent-soft); }}
.footer {{ height: 26px; min-height: 26px; display: flex; align-items: center; justify-content: space-between; padding: 0 12px; background: var(--card); border-top: 1px solid var(--border); color: var(--muted); font-size: 11px; }}
.toast {{ position: fixed; right: 14px; bottom: 36px; padding: 6px 10px; border-radius: 6px; background: var(--card); border: 1px solid var(--accent); color: var(--text); font-size: 11px; opacity: 0; pointer-events: none; transition: opacity 150ms; }}
.toast.show {{ opacity: 1; }}
</style>
</head>
<body>
<div class="tbl-wrap">
<table class="csv" id="csvTable"><thead>{thead}</thead><tbody>{tbody}</tbody></table>
</div>
<div class="footer"><span>Клик по заголовку — сортировка / клик по ячейке — копирование</span><span>{footer_right}</span></div>
<div class="toast" id="toast">Скопировано</div>
<script>
(() => {{
  const table = document.getElementById('csvTable');
  const tbody = table.querySelector('tbody');
  const toast = document.getElementById('toast');
  let sortCol = -1, sortAsc = true;
  table.querySelectorAll('th[data-col]').forEach(th => {{
    th.addEventListener('click', () => {{
      const col = parseInt(th.dataset.col, 10) + 1;
      sortAsc = (sortCol === col) ? !sortAsc : true;
      sortCol = col;
      const rows = Array.from(tbody.querySelectorAll('tr'));
      rows.sort((a, b) => {{
        const av = a.children[col]?.textContent ?? '';
        const bv = b.children[col]?.textContent ?? '';
        const an = Number(av), bn = Number(bv);
        if (av !== '' && bv !== '' && !Number.isNaN(an) && !Number.isNaN(bn)) {{
          return sortAsc ? an - bn : bn - an;
        }}
        return sortAsc ? av.localeCompare(bv) : bv.localeCompare(av);
      }});
      rows.forEach(r => tbody.appendChild(r));
    }});
  }});
  tbody.addEventListener('click', (e) => {{
    const td = e.target.closest('td');
    if (!td || td.classList.contains('rn')) return;
    navigator.clipboard?.writeText(td.textContent ?? '').then(() => {{
      toast.classList.add('show');
      setTimeout(() => toast.classList.remove('show'), 900);
    }}).catch(() => {{}});
  }});
}})();
</script>
</body>
</html>"#,
        footer_right = escape_html(&footer_right)
    )
}

pub fn render_media_html(
    encoded_filename: &str,
    is_video: bool,
    title: &str,
    info: &str,
    dark_mode: bool,
    accent_hex: &str,
) -> String {
    let vars = theme_vars_css(dark_mode, accent_hex);
    let base = base_scrollbar_css();
    let media_url = format!("https://ql-local.assets/{encoded_filename}");
    let safe_title = escape_html(title);
    let safe_info = escape_html(info);

    let media_el = if is_video {
        format!(
            r#"<div class="stage" id="stage">
  <video id="media" autoplay playsinline preload="auto" src="{media_url}"></video>
  <div class="bar-wrap" id="barWrap">
    <div class="bar">
      <div class="seek" id="seek">
        <div class="seek-buf" id="seekBuf"></div>
        <div class="seek-fill" id="seekFill"></div>
        <div class="seek-tip" id="seekTip">0:00</div>
      </div>
      <div class="row">
        <div class="grp">
          <button class="btn" id="playBtn" title="Пауза / Старт" aria-label="Play"></button>
          <button class="btn" id="backBtn" title="Назад 5с" aria-label="-5с">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 1 0 3-6.7L3 8"/><path d="M3 3v5h5"/></svg>
          </button>
          <button class="btn" id="fwdBtn" title="Вперёд 5с" aria-label="+5с">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-3-6.7L21 8"/><path d="M21 3v5h-5"/></svg>
          </button>
          <span class="time" id="timeTxt">0:00 / 0:00</span>
        </div>
        <div class="grp">
          <button class="btn" id="muteBtn" title="Звук" aria-label="Mute"></button>
          <input class="vol" id="vol" type="range" min="0" max="1" step="0.02" value="1" aria-label="Громкость">
          <button class="pill" id="speedBtn" title="Скорость">1x</button>
          <button class="btn" id="loopBtn" title="Повтор" aria-label="Loop">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m17 2 4 4-4 4"/><path d="M3 11v-1a4 4 0 0 1 4-4h14"/><path d="m7 22-4-4 4-4"/><path d="M21 13v1a4 4 0 0 1-4 4H3"/></svg>
          </button>
          <button class="btn" id="fsBtn" title="На весь экран" aria-label="Fullscreen">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M8 3H5a2 2 0 0 0-2 2v3"/><path d="M21 8V5a2 2 0 0 0-2-2h-3"/><path d="M3 16v3a2 2 0 0 0 2 2h3"/><path d="M16 21h3a2 2 0 0 0 2-2v-3"/></svg>
          </button>
        </div>
      </div>
    </div>
  </div>
</div>"#
        )
    } else {
        format!(
            r#"<div class="audio-card" id="stage">
  <div class="a-head">
    <div class="a-icon">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/></svg>
    </div>
    <div class="a-meta">
      <div class="title">{safe_title}</div>
      <div class="sub">{safe_info}</div>
    </div>
  </div>
  <audio id="media" autoplay preload="auto" src="{media_url}"></audio>
  <div class="seek" id="seek">
    <div class="seek-buf" id="seekBuf"></div>
    <div class="seek-fill" id="seekFill"></div>
    <div class="seek-tip" id="seekTip">0:00</div>
  </div>
  <div class="row">
    <div class="grp">
      <button class="btn" id="playBtn" title="Пауза / Старт" aria-label="Play"></button>
      <button class="btn" id="backBtn" title="Назад 5с" aria-label="-5с">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 1 0 3-6.7L3 8"/><path d="M3 3v5h5"/></svg>
      </button>
      <button class="btn" id="fwdBtn" title="Вперёд 5с" aria-label="+5с">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-3-6.7L21 8"/><path d="M21 3v5h-5"/></svg>
      </button>
      <span class="time" id="timeTxt">0:00 / 0:00</span>
    </div>
    <div class="grp">
      <button class="btn" id="muteBtn" title="Звук" aria-label="Mute"></button>
      <input class="vol" id="vol" type="range" min="0" max="1" step="0.02" value="1" aria-label="Громкость">
      <button class="pill" id="speedBtn" title="Скорость">1x</button>
      <button class="btn" id="loopBtn" title="Повтор" aria-label="Loop">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m17 2 4 4-4 4"/><path d="M3 11v-1a4 4 0 0 1 4-4h14"/><path d="m7 22-4-4 4-4"/><path d="M21 13v1a4 4 0 0 1-4 4H3"/></svg>
      </button>
    </div>
  </div>
</div>"#
        )
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; media-src https://ql-local.assets; style-src 'unsafe-inline'; script-src 'unsafe-inline';">
<style>
{vars}
{base}
body {{ display: flex; align-items: center; justify-content: center; width: 100vw; height: 100vh; overflow: hidden; background: var(--bg); user-select: none; }}
.stage {{ position: relative; width: 100%; height: 100%; display: flex; align-items: center; justify-content: center; background: #09090b; }}
video {{ width: 100%; height: 100%; object-fit: contain; outline: none; }}
.bar-wrap {{ position: absolute; left: 16px; right: 16px; bottom: 14px; transition: opacity 200ms ease, transform 200ms ease; }}
.bar-wrap.hide {{ opacity: 0; transform: translateY(6px); pointer-events: none; }}
.bar {{ background: rgba(18, 18, 22, 0.84); backdrop-filter: blur(12px); border: 1px solid rgba(255, 255, 255, 0.11); border-radius: 10px; padding: 10px 12px 9px 12px; display: flex; flex-direction: column; gap: 8px; }}
.audio-card {{ width: min(520px, calc(100% - 32px)); background: var(--card); border: 1px solid var(--border); border-radius: 12px; padding: 20px; display: flex; flex-direction: column; gap: 14px; }}
.a-head {{ display: flex; align-items: center; gap: 12px; min-width: 0; }}
.a-icon {{ width: 42px; height: 42px; min-width: 42px; border-radius: 10px; border: 1px solid var(--border); background: var(--bg); display: flex; align-items: center; justify-content: center; color: var(--accent); }}
.a-icon svg {{ width: 20px; height: 20px; }}
.a-meta {{ min-width: 0; flex: 1; }}
.title {{ font-size: 14px; font-weight: 600; color: var(--text); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }}
.sub {{ font-size: 12px; color: var(--muted); margin-top: 2px; }}
.seek {{ position: relative; width: 100%; height: 6px; border-radius: 999px; background: rgba(161, 161, 170, 0.24); cursor: pointer; transition: height 120ms ease; }}
.seek:hover {{ height: 8px; }}
.seek-buf {{ position: absolute; left: 0; top: 0; bottom: 0; width: 0%; border-radius: 999px; background: rgba(255, 255, 255, 0.22); pointer-events: none; }}
.seek-fill {{ position: absolute; left: 0; top: 0; bottom: 0; width: 0%; border-radius: 999px; background: var(--accent); pointer-events: none; }}
.seek-tip {{ position: absolute; bottom: 14px; transform: translateX(-50%); padding: 2px 6px; border-radius: 4px; background: rgba(16, 16, 20, 0.92); border: 1px solid rgba(255, 255, 255, 0.14); color: #f4f4f5; font-size: 11px; font-variant-numeric: tabular-nums; opacity: 0; pointer-events: none; transition: opacity 100ms; }}
.seek:hover .seek-tip {{ opacity: 1; }}
.row {{ display: flex; align-items: center; justify-content: space-between; gap: 8px; }}
.grp {{ display: flex; align-items: center; gap: 6px; }}
.btn {{ width: 28px; height: 28px; border-radius: 6px; border: 1px solid transparent; background: transparent; color: #e4e4e7; display: inline-flex; align-items: center; justify-content: center; cursor: pointer; padding: 0; transition: background 120ms, border-color 120ms, transform 90ms; }}
.audio-card .btn {{ color: var(--text); }}
.btn:hover {{ background: rgba(255, 255, 255, 0.09); border-color: rgba(255, 255, 255, 0.12); }}
.audio-card .btn:hover {{ background: rgba(128, 128, 140, 0.14); border-color: var(--border); }}
.btn:active {{ transform: scale(0.96); }}
.btn.active {{ color: var(--accent); border-color: var(--accent); }}
.btn svg {{ width: 16px; height: 16px; flex-shrink: 0; }}
.pill {{ height: 24px; padding: 0 8px; border-radius: 5px; border: 1px solid rgba(255, 255, 255, 0.16); background: transparent; color: #e4e4e7; font-size: 11px; font-weight: 600; cursor: pointer; font-variant-numeric: tabular-nums; }}
.audio-card .pill {{ color: var(--text); border-color: var(--border); }}
.pill:hover {{ border-color: var(--accent); }}
.time {{ font-size: 11.5px; color: #cbd5e1; font-variant-numeric: tabular-nums; margin-left: 4px; }}
.audio-card .time {{ color: var(--muted); }}
.vol {{ width: 68px; accent-color: var(--accent); cursor: pointer; height: 4px; }}
</style>
</head>
<body>
{media_el}
<script>
(() => {{
  const media = document.getElementById('media');
  const stage = document.getElementById('stage');
  const barWrap = document.getElementById('barWrap');
  const playBtn = document.getElementById('playBtn');
  const backBtn = document.getElementById('backBtn');
  const fwdBtn = document.getElementById('fwdBtn');
  const muteBtn = document.getElementById('muteBtn');
  const vol = document.getElementById('vol');
  const speedBtn = document.getElementById('speedBtn');
  const loopBtn = document.getElementById('loopBtn');
  const fsBtn = document.getElementById('fsBtn');
  const seek = document.getElementById('seek');
  const seekBuf = document.getElementById('seekBuf');
  const seekFill = document.getElementById('seekFill');
  const seekTip = document.getElementById('seekTip');
  const timeTxt = document.getElementById('timeTxt');

  const ICON_PLAY = '<svg viewBox="0 0 24 24" fill="currentColor"><polygon points="6 4 20 12 6 20 6 4"/></svg>';
  const ICON_PAUSE = '<svg viewBox="0 0 24 24" fill="currentColor"><rect x="6" y="4" width="4" height="16" rx="1"/><rect x="14" y="4" width="4" height="16" rx="1"/></svg>';
  const ICON_VOL = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>';
  const ICON_MUTE = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><line x1="22" y1="9" x2="16" y2="15"/><line x1="16" y1="9" x2="22" y2="15"/></svg>';

  const speeds = [0.5, 0.75, 1, 1.25, 1.5, 2];
  let speedIdx = 2;
  let hideTimer = null;

  try {{
    const savedVol = localStorage.getItem('et_ql_vol');
    if (savedVol !== null) {{
      const v = Math.max(0, Math.min(1, parseFloat(savedVol)));
      if (!Number.isNaN(v)) {{ media.volume = v; vol.value = String(v); }}
    }}
  }} catch (_) {{}}

  function fmt(s) {{
    if (!Number.isFinite(s) || s < 0) return '0:00';
    const m = Math.floor(s / 60);
    const sec = Math.floor(s % 60);
    return m + ':' + (sec < 10 ? '0' : '') + sec;
  }}

  function syncPlayIcon() {{
    playBtn.innerHTML = media.paused ? ICON_PLAY : ICON_PAUSE;
  }}

  function syncMuteIcon() {{
    muteBtn.innerHTML = (media.muted || media.volume === 0) ? ICON_MUTE : ICON_VOL;
  }}

  function syncProgress() {{
    const dur = media.duration || 0;
    const cur = media.currentTime || 0;
    const pct = dur > 0 ? Math.min(100, (cur / dur) * 100) : 0;
    seekFill.style.width = pct + '%';
    timeTxt.textContent = fmt(cur) + ' / ' + fmt(dur);
    if (dur > 0 && media.buffered && media.buffered.length > 0) {{
      const end = media.buffered.end(media.buffered.length - 1);
      seekBuf.style.width = Math.min(100, (end / dur) * 100) + '%';
    }}
  }}

  function bumpBar() {{
    if (!barWrap) return;
    barWrap.classList.remove('hide');
    clearTimeout(hideTimer);
    if (!media.paused) {{
      hideTimer = setTimeout(() => barWrap.classList.add('hide'), 2200);
    }}
  }}

  function togglePlay() {{
    if (media.paused) media.play().catch(() => {{}});
    else media.pause();
    bumpBar();
  }}

  playBtn.addEventListener('click', (e) => {{ e.stopPropagation(); togglePlay(); playBtn.blur(); }});
  backBtn.addEventListener('click', (e) => {{ e.stopPropagation(); media.currentTime = Math.max(0, media.currentTime - 5); backBtn.blur(); bumpBar(); }});
  fwdBtn.addEventListener('click', (e) => {{ e.stopPropagation(); media.currentTime = Math.min(media.duration || media.currentTime + 5, media.currentTime + 5); fwdBtn.blur(); bumpBar(); }});
  muteBtn.addEventListener('click', (e) => {{ e.stopPropagation(); media.muted = !media.muted; syncMuteIcon(); muteBtn.blur(); bumpBar(); }});
  vol.addEventListener('input', () => {{
    media.volume = parseFloat(vol.value);
    media.muted = media.volume === 0;
    try {{ localStorage.setItem('et_ql_vol', String(media.volume)); }} catch (_) {{}}
    syncMuteIcon();
  }});
  speedBtn.addEventListener('click', (e) => {{
    e.stopPropagation();
    speedIdx = (speedIdx + 1) % speeds.length;
    media.playbackRate = speeds[speedIdx];
    speedBtn.textContent = speeds[speedIdx] + 'x';
    speedBtn.blur();
    bumpBar();
  }});
  loopBtn.addEventListener('click', (e) => {{
    e.stopPropagation();
    media.loop = !media.loop;
    loopBtn.classList.toggle('active', media.loop);
    loopBtn.blur();
  }});
  if (fsBtn) {{
    fsBtn.addEventListener('click', (e) => {{
      e.stopPropagation();
      if (!document.fullscreenElement) stage.requestFullscreen?.().catch(() => {{}});
      else document.exitFullscreen?.().catch(() => {{}});
      fsBtn.blur();
    }});
    media.addEventListener('click', togglePlay);
    media.addEventListener('dblclick', () => {{
      if (!document.fullscreenElement) stage.requestFullscreen?.().catch(() => {{}});
      else document.exitFullscreen?.().catch(() => {{}});
    }});
  }}

  let scrubbing = false;
  function scrubAt(clientX) {{
    const rect = seek.getBoundingClientRect();
    const ratio = Math.max(0, Math.min(1, (clientX - rect.left) / Math.max(1, rect.width)));
    const dur = media.duration || 0;
    if (dur > 0) media.currentTime = ratio * dur;
    syncProgress();
  }}
  seek.addEventListener('mousedown', (e) => {{ scrubbing = true; scrubAt(e.clientX); }});
  window.addEventListener('mousemove', (e) => {{
    bumpBar();
    if (scrubbing) scrubAt(e.clientX);
  }});
  window.addEventListener('mouseup', () => {{ scrubbing = false; }});
  seek.addEventListener('mousemove', (e) => {{
    const rect = seek.getBoundingClientRect();
    const ratio = Math.max(0, Math.min(1, (e.clientX - rect.left) / Math.max(1, rect.width)));
    const dur = media.duration || 0;
    seekTip.style.left = (ratio * 100) + '%';
    seekTip.textContent = fmt(ratio * dur);
  }});

  window.addEventListener('keydown', (e) => {{
    if (e.code === 'Space' || e.code === 'Escape') {{
      e.preventDefault();
      e.stopPropagation();
      if (window.chrome && window.chrome.webview) {{
        window.chrome.webview.postMessage('ql:close');
      }}
      return;
    }}
    if (e.code === 'KeyK') {{ togglePlay(); return; }}
    if (e.code === 'ArrowLeft') media.currentTime = Math.max(0, media.currentTime - 5);
    else if (e.code === 'ArrowRight') media.currentTime = Math.min(media.duration || media.currentTime + 5, media.currentTime + 5);
    else if (e.code === 'KeyM') {{ media.muted = !media.muted; syncMuteIcon(); }}
    else if (e.code === 'KeyF' && fsBtn) {{
      if (!document.fullscreenElement) stage.requestFullscreen?.().catch(() => {{}});
      else document.exitFullscreen?.().catch(() => {{}});
    }}
  }});

  media.addEventListener('play', () => {{ syncPlayIcon(); bumpBar(); }});
  media.addEventListener('pause', () => {{ syncPlayIcon(); bumpBar(); }});
  media.addEventListener('timeupdate', syncProgress);
  media.addEventListener('loadedmetadata', syncProgress);
  media.addEventListener('progress', syncProgress);
  syncPlayIcon();
  syncMuteIcon();
  media.play().catch(() => {{}});
}})();
</script>
</body>
</html>"#
    )
}

pub fn render_office_fallback_html(
    blocks: &[DocBlockData],
    dark_mode: bool,
    accent_hex: &str,
) -> String {
    let vars = theme_vars_css(dark_mode, accent_hex);
    let base = base_scrollbar_css();
    let mut body = String::with_capacity(blocks.len() * 64);

    for b in blocks {
        let safe = escape_html(&b.text).replace('\u{2022}', "-");
        match b.kind {
            DocBlockKind::Heading1 => body.push_str(&format!("<h1>{safe}</h1>")),
            DocBlockKind::Heading2 => body.push_str(&format!("<h2>{safe}</h2>")),
            DocBlockKind::Heading3 => body.push_str(&format!("<h3>{safe}</h3>")),
            DocBlockKind::Paragraph => body.push_str(&format!("<p>{safe}</p>")),
            DocBlockKind::ListItem => {
                let pad = b.indent_level as usize * 18;
                let pref = escape_html(&b.prefix);
                body.push_str(&format!(
                    "<div class=\"li\" style=\"padding-left:{pad}px\"><span class=\"p\">{pref}</span><span>{safe}</span></div>"
                ));
            }
            DocBlockKind::Quote => body.push_str(&format!("<blockquote>{safe}</blockquote>")),
            DocBlockKind::CodeBlock => {
                body.push_str(&format!("<pre><code>{safe}</code></pre>"))
            }
            DocBlockKind::Divider => body.push_str("<hr>"),
            DocBlockKind::TableRow => body.push_str(&format!("<div class=\"tr\">{safe}</div>")),
        }
    }

    format!(
        r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline';">
<style>
{vars}
{base}
.doc {{ max-width: 860px; margin: 0 auto; padding: 24px 28px 36px 28px; font-size: 14px; line-height: 1.6; overflow-wrap: anywhere; }}
h1 {{ font-size: 21px; border-bottom: 1px solid var(--border); padding-bottom: 6px; }}
h2 {{ font-size: 17px; margin-top: 18px; }}
h3 {{ font-size: 15px; margin-top: 14px; }}
.li {{ display: flex; gap: 8px; margin: 4px 0; }}
.li .p {{ color: var(--accent); font-weight: 600; }}
.tr {{ padding: 6px 10px; border: 1px solid var(--border); border-radius: 4px; background: var(--card); margin: 4px 0; font-family: "Cascadia Code", Consolas, monospace; font-size: 12px; }}
blockquote {{ margin: 10px 0; padding: 8px 12px; border-left: 3px solid var(--accent); background: var(--card); color: var(--muted); }}
pre {{ background: var(--code-bg); border: 1px solid var(--border); border-radius: 6px; padding: 10px; overflow-x: auto; }}
hr {{ border: none; border-top: 1px solid var(--border); margin: 16px 0; }}
</style>
</head>
<body><main class="doc">{body}</main></body>
</html>"#
    )
}

pub fn render_3d_viewer_html(
    encoded_filename: &str,
    ext: &str,
    dark_mode: bool,
    accent_hex: &str,
) -> String {
    let vars = theme_vars_css(dark_mode, accent_hex);
    let base = base_scrollbar_css();
    let model_url = format!("https://ql-local.assets/{encoded_filename}");
    let safe_ext = escape_html(ext);

    format!(
        r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; connect-src https://ql-local.assets; style-src 'unsafe-inline'; script-src 'unsafe-inline';">
<style>
{vars}
{base}
body {{ position: relative; width: 100vw; height: 100vh; overflow: hidden; background: var(--bg); }}
canvas {{ width: 100%; height: 100%; display: block; cursor: grab; }}
canvas:active {{ cursor: grabbing; }}
.hud-top {{ position: absolute; top: 12px; right: 12px; display: flex; gap: 8px; }}
.pill {{ height: 28px; padding: 0 11px; border-radius: 6px; border: 1px solid var(--border); background: rgba(24,24,27,0.72); color: var(--text); font-size: 12px; cursor: pointer; display: flex; align-items: center; }}
.pill:hover {{ border-color: var(--accent); }}
.hud-bot {{ position: absolute; left: 12px; bottom: 12px; padding: 4px 10px; border-radius: 6px; border: 1px solid var(--border); background: rgba(24,24,27,0.72); color: var(--muted); font-size: 11px; }}
</style>
</head>
<body>
<canvas id="gl"></canvas>
<div class="hud-top">
  <button class="pill" id="wireBtn">Сетка</button>
  <button class="pill" id="resetBtn">Сброс камеры</button>
</div>
<div class="hud-bot" id="stats">Загрузка 3D-модели...</div>
<script>
(() => {{
  const canvas = document.getElementById('gl');
  const stats = document.getElementById('stats');
  const gl = canvas.getContext('webgl2', {{ antialias: true }});
  if (!gl) {{ stats.textContent = 'WebGL2 недоступен'; return; }}

  const vsSrc = `#version 300 es
  layout(location=0) in vec3 aPos;
  layout(location=1) in vec3 aNorm;
  uniform mat4 uMvp;
  uniform mat4 uModel;
  out vec3 vNorm;
  void main() {{
    vNorm = mat3(uModel) * aNorm;
    gl_Position = uMvp * vec4(aPos, 1.0);
  }}`;
  const fsSrc = `#version 300 es
  precision highp float;
  in vec3 vNorm;
  uniform vec3 uColor;
  out vec4 frag;
  void main() {{
    vec3 n = normalize(vNorm);
    vec3 l1 = normalize(vec3(0.5, 0.8, 0.6));
    vec3 l2 = normalize(vec3(-0.6, -0.3, -0.5));
    float d = max(dot(n, l1), 0.0) * 0.78 + max(dot(n, l2), 0.0) * 0.22 + 0.18;
    frag = vec4(uColor * min(d, 1.15), 1.0);
  }}`;

  function compile(type, src) {{
    const s = gl.createShader(type);
    gl.shaderSource(s, src);
    gl.compileShader(s);
    return s;
  }}
  const prog = gl.createProgram();
  gl.attachShader(prog, compile(gl.VERTEX_SHADER, vsSrc));
  gl.attachShader(prog, compile(gl.FRAGMENT_SHADER, fsSrc));
  gl.linkProgram(prog);
  gl.useProgram(prog);

  const uMvp = gl.getUniformLocation(prog, 'uMvp');
  const uModel = gl.getUniformLocation(prog, 'uModel');
  const uColor = gl.getUniformLocation(prog, 'uColor');

  function parseSTL(buf) {{
    const dv = new DataView(buf);
    if (buf.byteLength > 84) {{
      const count = dv.getUint32(80, true);
      if (84 + count * 50 === buf.byteLength) {{
        const pos = new Float32Array(count * 9);
        const norm = new Float32Array(count * 9);
        let off = 84;
        for (let i = 0; i < count; i++) {{
          const nx = dv.getFloat32(off, true), ny = dv.getFloat32(off + 4, true), nz = dv.getFloat32(off + 8, true);
          for (let v = 0; v < 3; v++) {{
            const vo = off + 12 + v * 12;
            const idx = i * 9 + v * 3;
            pos[idx] = dv.getFloat32(vo, true);
            pos[idx + 1] = dv.getFloat32(vo + 4, true);
            pos[idx + 2] = dv.getFloat32(vo + 8, true);
            norm[idx] = nx; norm[idx + 1] = ny; norm[idx + 2] = nz;
          }}
          off += 50;
        }}
        return {{ pos, norm }};
      }}
    }}
    const txt = new TextDecoder().decode(buf);
    const verts = [];
    const norms = [];
    let cn = [0, 1, 0];
    for (const raw of txt.split('\n')) {{
      const p = raw.trim().split(/\s+/);
      if (p[0] === 'facet' && p[1] === 'normal') cn = [+p[2], +p[3], +p[4]];
      else if (p[0] === 'vertex') {{ verts.push(+p[1], +p[2], +p[3]); norms.push(cn[0], cn[1], cn[2]); }}
    }}
    return {{ pos: new Float32Array(verts), norm: new Float32Array(norms) }};
  }}

  function parseOBJ(txt) {{
    const vs = [], pos = [], norm = [];
    for (const raw of txt.split('\n')) {{
      const p = raw.trim().split(/\s+/);
      if (p[0] === 'v') vs.push([+p[1], +p[2], +p[3]]);
      else if (p[0] === 'f' && p.length >= 4) {{
        const idx = p.slice(1).map(tok => {{
          const i = parseInt(tok.split('/')[0], 10);
          return i < 0 ? vs.length + i : i - 1;
        }});
        for (let k = 1; k + 1 < idx.length; k++) {{
          const a = vs[idx[0]], b = vs[idx[k]], c = vs[idx[k + 1]];
          if (!a || !b || !c) continue;
          const ux = b[0]-a[0], uy = b[1]-a[1], uz = b[2]-a[2];
          const vx = c[0]-a[0], vy = c[1]-a[1], vz = c[2]-a[2];
          const nx = uy*vz - uz*vy, ny = uz*vx - ux*vz, nz = ux*vy - uy*vx;
          const l = Math.hypot(nx, ny, nz) || 1;
          for (const pt of [a, b, c]) {{
            pos.push(pt[0], pt[1], pt[2]);
            norm.push(nx/l, ny/l, nz/l);
          }}
        }}
      }}
    }}
    return {{ pos: new Float32Array(pos), norm: new Float32Array(norm) }};
  }}

  function parseGLB(buf) {{
    const dv = new DataView(buf);
    if (dv.getUint32(0, true) !== 0x46546C67) return null;
    const jsonLen = dv.getUint32(12, true);
    const json = JSON.parse(new TextDecoder().decode(new Uint8Array(buf, 20, jsonLen)));
    const binOff = 20 + jsonLen + 8;
    const bin = buf.slice(binOff);
    const prim = json.meshes?.[0]?.primitives?.[0];
    if (!prim) return null;
    function readAccessor(accIdx) {{
      const acc = json.accessors[accIdx];
      const bv = json.bufferViews[acc.bufferView];
      const off = (bv.byteOffset || 0) + (acc.byteOffset || 0);
      const comps = acc.type === 'VEC3' ? 3 : 1;
      const count = acc.count * comps;
      if (acc.componentType === 5126) return new Float32Array(bin, off, count);
      if (acc.componentType === 5123) return new Uint16Array(bin, off, count);
      if (acc.componentType === 5125) return new Uint32Array(bin, off, count);
      return null;
    }}
    const rawPos = readAccessor(prim.attributes.POSITION);
    if (!rawPos) return null;
    const rawIdx = prim.indices !== undefined ? readAccessor(prim.indices) : null;
    const triCount = rawIdx ? rawIdx.length / 3 : rawPos.length / 9;
    const pos = new Float32Array(triCount * 9);
    const norm = new Float32Array(triCount * 9);
    for (let t = 0; t < triCount; t++) {{
      const i0 = rawIdx ? rawIdx[t*3] : t*3;
      const i1 = rawIdx ? rawIdx[t*3+1] : t*3+1;
      const i2 = rawIdx ? rawIdx[t*3+2] : t*3+2;
      const a = [rawPos[i0*3], rawPos[i0*3+1], rawPos[i0*3+2]];
      const b = [rawPos[i1*3], rawPos[i1*3+1], rawPos[i1*3+2]];
      const c = [rawPos[i2*3], rawPos[i2*3+1], rawPos[i2*3+2]];
      const ux = b[0]-a[0], uy = b[1]-a[1], uz = b[2]-a[2];
      const vx = c[0]-a[0], vy = c[1]-a[1], vz = c[2]-a[2];
      const nx = uy*vz - uz*vy, ny = uz*vx - ux*vz, nz = ux*vy - uy*vx;
      const l = Math.hypot(nx, ny, nz) || 1;
      [a, b, c].forEach((pt, v) => {{
        const o = t*9 + v*3;
        pos[o]=pt[0]; pos[o+1]=pt[1]; pos[o+2]=pt[2];
        norm[o]=nx/l; norm[o+1]=ny/l; norm[o+2]=nz/l;
      }});
    }}
    return {{ pos, norm }};
  }}

  function mul4(a, b) {{
    const r = new Float32Array(16);
    for (let c=0;c<4;c++) for (let row=0;row<4;row++)
      r[c*4+row] = a[row]*b[c*4] + a[4+row]*b[c*4+1] + a[8+row]*b[c*4+2] + a[12+row]*b[c*4+3];
    return r;
  }}

  let yaw = 0.6, pitch = 0.4, dist = 2.6, wireframe = false, drag = false, lx = 0, ly = 0;
  let vao = null, vertCount = 0;

  function render() {{
    const dpr = window.devicePixelRatio || 1;
    const w = Math.max(1, Math.floor(canvas.clientWidth * dpr));
    const h = Math.max(1, Math.floor(canvas.clientHeight * dpr));
    if (canvas.width !== w || canvas.height !== h) {{ canvas.width = w; canvas.height = h; }}
    gl.viewport(0, 0, w, h);
    gl.enable(gl.DEPTH_TEST);
    gl.clearColor({bg_rgb}, 1.0);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    if (!vao || vertCount === 0) return;

    const fov = 0.85, asp = w / h, near = 0.05, far = 50.0;
    const f = 1 / Math.tan(fov / 2);
    const proj = new Float32Array([f/asp,0,0,0, 0,f,0,0, 0,0,(far+near)/(near-far),-1, 0,0,(2*far*near)/(near-far),0]);
    const cy = Math.cos(yaw), sy = Math.sin(yaw), cp = Math.cos(pitch), sp = Math.sin(pitch);
    const rotY = new Float32Array([cy,0,-sy,0, 0,1,0,0, sy,0,cy,0, 0,0,0,1]);
    const rotX = new Float32Array([1,0,0,0, 0,cp,sp,0, 0,-sp,cp,0, 0,0,0,1]);
    const trans = new Float32Array([1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,-dist,1]);
    const model = mul4(rotX, rotY);
    const mvp = mul4(proj, mul4(trans, model));

    gl.uniformMatrix4fv(uModel, false, model);
    gl.uniformMatrix4fv(uMvp, false, mvp);
    gl.uniform3f(uColor, 0.72, 0.76, 0.86);
    gl.bindVertexArray(vao);
    gl.drawArrays(wireframe ? gl.LINES : gl.TRIANGLES, 0, vertCount);
  }}

  fetch('{model_url}').then(r => r.arrayBuffer()).then(buf => {{
    const ext = '{safe_ext}'.toLowerCase();
    let mesh = null;
    if (ext === 'stl') mesh = parseSTL(buf);
    else if (ext === 'obj') mesh = parseOBJ(new TextDecoder().decode(buf));
    else if (ext === 'glb') mesh = parseGLB(buf);
    if (!mesh || mesh.pos.length === 0) {{ stats.textContent = 'Не удалось разобрать 3D-модель'; return; }}

    let minX=1e9,minY=1e9,minZ=1e9,maxX=-1e9,maxY=-1e9,maxZ=-1e9;
    for (let i=0;i<mesh.pos.length;i+=3) {{
      minX=Math.min(minX,mesh.pos[i]); maxX=Math.max(maxX,mesh.pos[i]);
      minY=Math.min(minY,mesh.pos[i+1]); maxY=Math.max(maxY,mesh.pos[i+1]);
      minZ=Math.min(minZ,mesh.pos[i+2]); maxZ=Math.max(maxZ,mesh.pos[i+2]);
    }}
    const cx=(minX+maxX)/2, cy=(minY+maxY)/2, cz=(minZ+maxZ)/2;
    const scale = 1.6 / (Math.max(maxX-minX, maxY-minY, maxZ-minZ) || 1);
    for (let i=0;i<mesh.pos.length;i+=3) {{
      mesh.pos[i]=(mesh.pos[i]-cx)*scale;
      mesh.pos[i+1]=(mesh.pos[i+1]-cy)*scale;
      mesh.pos[i+2]=(mesh.pos[i+2]-cz)*scale;
    }}

    vao = gl.createVertexArray();
    gl.bindVertexArray(vao);
    const pb = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, pb); gl.bufferData(gl.ARRAY_BUFFER, mesh.pos, gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 3, gl.FLOAT, false, 0, 0);
    const nb = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, nb); gl.bufferData(gl.ARRAY_BUFFER, mesh.norm, gl.STATIC_DRAW);
    gl.enableVertexAttribArray(1); gl.vertexAttribPointer(1, 3, gl.FLOAT, false, 0, 0);
    vertCount = mesh.pos.length / 3;
    stats.textContent = `${{vertCount}} вершин / ${{Math.floor(vertCount/3)}} треугольников`;
    render();
  }}).catch(() => {{ stats.textContent = 'Ошибка загрузки модели'; }});

  canvas.addEventListener('mousedown', e => {{ drag = true; lx = e.clientX; ly = e.clientY; }});
  window.addEventListener('mouseup', () => {{ drag = false; }});
  window.addEventListener('mousemove', e => {{
    if (!drag) return;
    yaw += (e.clientX - lx) * 0.01;
    pitch = Math.max(-1.45, Math.min(1.45, pitch + (e.clientY - ly) * 0.01));
    lx = e.clientX; ly = e.clientY;
    render();
  }});
  canvas.addEventListener('wheel', e => {{
    e.preventDefault();
    dist = Math.max(0.8, Math.min(8.0, dist + e.deltaY * 0.002));
    render();
  }}, {{ passive: false }});
  window.addEventListener('resize', render);
  document.getElementById('wireBtn').addEventListener('click', () => {{ wireframe = !wireframe; render(); }});
  document.getElementById('resetBtn').addEventListener('click', () => {{ yaw=0.6; pitch=0.4; dist=2.6; render(); }});
}})();
</script>
</body>
</html>"#,
        bg_rgb = if dark_mode {
            "0.063, 0.063, 0.071"
        } else {
            "0.957, 0.957, 0.961"
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_markdown_html_security_and_cleanliness() {
        let md = "# Заголовок\n\n<script>alert(1)</script>\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n![img](pic.png)\n";
        let html = render_markdown_html(md, true, "#8b5cf6");
        assert!(!html.contains("<script>"));
        assert!(html.contains("Content-Security-Policy"));
        assert!(html.contains("https://ql-local.assets/pic.png"));
        assert!(html.contains("<table>"));
        assert!(!html.contains('•'));
    }

    #[test]
    fn test_csv_html_escapes_entities() {
        let page = CsvPageResult {
            headers: vec!["col<1>".to_string()],
            rows: vec![vec!["<b>val</b>".to_string()]],
            start_row: 1,
            total_rows: 1,
            column_count: 1,
            page_index: 0,
            page_count: 1,
            delimiter_label: "CSV (,)",
            truncated_at_cap: false,
        };
        let html = render_csv_page_html(&page, true, "#8b5cf6");
        assert!(html.contains("&lt;b&gt;val&lt;/b&gt;"));
        assert!(html.contains("col&lt;1&gt;"));
        assert!(!html.contains('•'));
    }

    #[test]
    fn test_3d_viewer_html_is_offline() {
        let html = render_3d_viewer_html("cube.stl", "stl", true, "#8b5cf6");
        assert!(html.contains("webgl2"));
        assert!(!html.contains("unpkg.com"));
        assert!(!html.contains("jsdelivr.net"));
        assert!(!html.contains("cdnjs.cloudflare.com"));
    }

    #[test]
    fn test_custom_media_player_autoplay_and_no_native_controls() {
        let html = render_media_html("clip.mp4", true, "clip.mp4", "MP4 / 10 МБ", true, "#8b5cf6");
        assert!(html.contains("autoplay"));
        assert!(html.contains("id=\"playBtn\""));
        assert!(html.contains("id=\"speedBtn\""));
        assert!(html.contains("id=\"loopBtn\""));
        assert!(html.contains("id=\"seek\""));
        assert!(!html.contains("<video controls"));
        assert!(!html.contains('•'));
    }
}
