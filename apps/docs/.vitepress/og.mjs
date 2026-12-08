import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import satori from "satori";
import { Resvg } from "@resvg/resvg-js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.resolve(__dirname, "..");

export const OG_WIDTH = 1200;
export const OG_HEIGHT = 630;
export const DEFAULT_SITE_URL = "https://monte.trade";
export const DEFAULT_SITE_DESCRIPTION =
  "Open-source Rust & Python market-making framework across CEXs and on-chain order books.";

export function resolveSiteUrl() {
  const explicit = process.env.SITE_URL?.trim();
  if (explicit) {
    return explicit.replace(/\/+$/, "");
  }
  if (process.env.VERCEL_ENV === "preview" && process.env.VERCEL_URL) {
    return `https://${process.env.VERCEL_URL.replace(/^https?:\/\//, "").replace(/\/+$/, "")}`;
  }
  return DEFAULT_SITE_URL;
}

export function getRoutePath(relativePath) {
  const normalized = relativePath.replace(/\\/g, "/");
  if (normalized === "index.md") {
    return "/";
  }
  if (normalized.endsWith("/index.md")) {
    return `/${normalized.slice(0, -"index.md".length)}`;
  }
  return `/${normalized.replace(/\.md$/, "")}`;
}

export function getOgImageRelPath(relativePath) {
  const normalized = relativePath.replace(/\\/g, "/");
  return `og/${normalized.replace(/\.md$/, ".png")}`;
}

export function getCategoryLabel(relativePath) {
  const normalized = relativePath.replace(/\\/g, "/");
  if (normalized === "index.md") return "DOCUMENTATION";
  if (normalized.startsWith("signals/")) return "SIGNAL LIBRARY";
  if (normalized.startsWith("concepts/")) return "CONCEPTS";
  if (normalized.startsWith("architecture/")) return "ARCHITECTURE";
  if (normalized.startsWith("core-workflow/")) return "RESEARCH WORKFLOW";
  if (normalized.startsWith("recipes/")) return "RECIPES";
  if (normalized.startsWith("venues/market-data/")) return "MARKET DATA VENUES";
  if (normalized.startsWith("venues/order-entry/")) return "ORDER ENTRY VENUES";
  if (normalized.startsWith("venues/")) return "VENUES";
  if (normalized.startsWith("operations/")) return "OPERATIONS";
  if (normalized.startsWith("reference/")) return "REFERENCE";
  if (normalized.startsWith("checklists/")) return "CHECKLISTS";
  if (normalized.startsWith("analysis/")) return "ANALYSIS";
  return "GETTING STARTED";
}

function stripInlineMarkdown(text) {
  const codeSpans = [];
  const withPlaceholders = text.replace(/`([^`]+)`/g, (_, code) => {
    const idx = codeSpans.push(code) - 1;
    return `\u0000CODE${idx}\u0000`;
  });

  const stripped = withPlaceholders
    .replace(/!\[([^\]]*)\]\([^)]+\)/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/__([^_]+)__/g, "$1")
    .replace(/\*([^*]+)\*/g, "$1")
    .replace(/(^|[\s(])_([^_]+)_(?=[\s).,;:!?]|$)/g, "$1$2")
    .replace(/<\/?[a-z][a-z0-9-]*(?:\s+[^>]*)?>/gi, "")
    .replace(/&amp;/g, "&")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"');

  return stripped
    .replace(/\u0000CODE(\d+)\u0000/g, (_, idx) => codeSpans[Number(idx)])
    .replace(/\s+/g, " ")
    .trim();
}

function truncateText(text, maxChars) {
  if (text.length <= maxChars) return text;
  const sliced = text.slice(0, maxChars - 1);
  const lastSpace = sliced.lastIndexOf(" ");
  const cut = lastSpace > maxChars * 0.6 ? sliced.slice(0, lastSpace) : sliced;
  return `${cut.replace(/[,;:\s-]+$/, "")}…`;
}

export function extractPageDescription(
  markdown,
  fallback = DEFAULT_SITE_DESCRIPTION
) {
  if (!markdown) return fallback;

  // Strip YAML frontmatter if present.
  const body = markdown.replace(/^---\r?\n[\s\S]*?\r?\n---\r?\n?/, "");
  const lines = body.split(/\r?\n/);

  // Start after the first H1 heading if present.
  const h1Index = lines.findIndex((line) => /^#\s+/.test(line));
  const start = h1Index >= 0 ? h1Index + 1 : 0;

  let inCodeBlock = false;
  let inList = false;
  const paragraphLines = [];
  const bullets = [];
  const blockquoteLines = [];
  let collectedBlockquote = false;

  for (let i = start; i < lines.length; i++) {
    const raw = lines[i];
    const trimmed = raw.trim();

    if (trimmed.startsWith("```") || trimmed.startsWith("~~~")) {
      inCodeBlock = !inCodeBlock;
      if (paragraphLines.length > 0 || bullets.length > 0) break;
      continue;
    }
    if (inCodeBlock) continue;

    if (!trimmed) {
      if (paragraphLines.length > 0) break;
      if (blockquoteLines.length > 0) collectedBlockquote = true;
      inList = false;
      continue;
    }

    if (/^#{1,6}\s+/.test(trimmed)) {
      if (paragraphLines.length > 0 || bullets.length > 0) break;
      inList = false;
      continue;
    }

    if (trimmed.startsWith(">")) {
      if (paragraphLines.length > 0) break;
      if (!collectedBlockquote) {
        const quoteText = trimmed.replace(/^>\s?/, "").trim();
        if (quoteText) blockquoteLines.push(quoteText);
      }
      inList = false;
      continue;
    }

    // Skip images, tables, horizontal rules, and HTML comments.
    if (
      trimmed.startsWith("![") ||
      trimmed.startsWith("|") ||
      trimmed.startsWith("<!--") ||
      /^[-*_]{3,}$/.test(trimmed)
    ) {
      if (paragraphLines.length > 0) break;
      inList = false;
      continue;
    }

    // Bullet or numbered list item.
    const listMatch = trimmed.match(/^(?:[-*+]|\d+\.)\s+(.*)$/);
    if (listMatch) {
      if (paragraphLines.length > 0) break;
      bullets.push([listMatch[1]]);
      inList = true;
      continue;
    }

    // Continuation line of a list item.
    if (inList) {
      bullets[bullets.length - 1].push(trimmed);
      continue;
    }

    // If we already collected a lead bullet list, don't fall through to a later paragraph.
    if (bullets.length > 0) {
      break;
    }

    // Skip short standalone label lines like "Related docs:" before a list.
    if (paragraphLines.length === 0 && trimmed.length < 30 && trimmed.endsWith(":")) {
      if (blockquoteLines.length > 0) break;
      continue;
    }

    paragraphLines.push(trimmed);
  }

  let candidate = "";
  if (paragraphLines.length > 0) {
    candidate = stripInlineMarkdown(paragraphLines.join(" "));
  } else if (blockquoteLines.length > 0 && bullets.length === 0) {
    candidate = stripInlineMarkdown(blockquoteLines.join(" "));
  } else if (bullets.length > 0) {
    const cleaned = bullets
      .map((b) => stripInlineMarkdown(b.join(" ")))
      .filter(Boolean);
    if (cleaned.length > 0) {
      candidate = cleaned[0];
      if (candidate.length < 95 && cleaned.length > 1) {
        candidate = `${candidate} ${cleaned[1]}`;
      }
    }
  } else if (blockquoteLines.length > 0) {
    candidate = stripInlineMarkdown(blockquoteLines.join(" "));
  }

  if (!candidate) return fallback;
  const cleanedCandidate = candidate.replace(/:$/, ".");
  return truncateText(cleanedCandidate, 175);
}

let cachedAssets = null;

function loadAssets() {
  if (cachedAssets) return cachedAssets;

  const interDir = path.join(appRoot, "node_modules/@fontsource/inter/files");
  const monoDir = path.join(
    appRoot,
    "node_modules/@fontsource/jetbrains-mono/files"
  );

  const fonts = [
    {
      name: "Inter",
      data: fs.readFileSync(path.join(interDir, "inter-latin-400-normal.woff")),
      weight: 400,
      style: "normal",
    },
    {
      name: "Inter",
      data: fs.readFileSync(path.join(interDir, "inter-latin-600-normal.woff")),
      weight: 600,
      style: "normal",
    },
    {
      name: "Inter",
      data: fs.readFileSync(path.join(interDir, "inter-latin-700-normal.woff")),
      weight: 700,
      style: "normal",
    },
    {
      name: "JetBrains Mono",
      data: fs.readFileSync(
        path.join(monoDir, "jetbrains-mono-latin-500-normal.woff")
      ),
      weight: 500,
      style: "normal",
    },
  ];

  // Rasterize monte-logo.svg once at 2x resolution so gradients & clip paths render identically.
  const logoSvgPath = path.join(appRoot, "public/monte-logo.svg");
  const logoSvg = fs.readFileSync(logoSvgPath, "utf8");
  const logoPng = new Resvg(logoSvg, {
    fitTo: { mode: "width", value: 244 },
  })
    .render()
    .asPng();
  const logoDataUri = `data:image/png;base64,${Buffer.from(logoPng).toString("base64")}`;

  cachedAssets = { fonts, logoDataUri };
  return cachedAssets;
}

function chooseTitleFontSize(title) {
  if (title.length <= 24) return 64;
  if (title.length <= 42) return 54;
  if (title.length <= 64) return 46;
  return 40;
}

function buildCardElement({
  title,
  description,
  category,
  routePath,
  displayHost,
  logoDataUri,
}) {
  const displayTitle = truncateText(title || "monte", 88);
  const displayDescription = truncateText(
    description || DEFAULT_SITE_DESCRIPTION,
    175
  );
  const titleFontSize = chooseTitleFontSize(displayTitle);
  const displayPath =
    routePath === "/" ? displayHost : `${displayHost}${routePath}`;

  // Subtle decorative order-book bars in the right background for visual identity.
  const ladderWidths = [160, 118, 84, 140, 62, 104, 76, 132];

  return {
    type: "div",
    props: {
      style: {
        width: `${OG_WIDTH}px`,
        height: `${OG_HEIGHT}px`,
        display: "flex",
        position: "relative",
        overflow: "hidden",
        backgroundColor: "#070914",
        backgroundImage:
          "radial-gradient(circle at 88% 12%, rgba(99, 69, 255, 0.34), rgba(7, 9, 20, 0) 52%), radial-gradient(circle at 12% 94%, rgba(149, 220, 255, 0.16), rgba(7, 9, 20, 0) 48%)",
        fontFamily: "Inter",
        color: "#F8FAFC",
      },
      children: [
        // Top accent gradient line
        {
          type: "div",
          props: {
            style: {
              position: "absolute",
              top: 0,
              left: 0,
              width: `${OG_WIDTH}px`,
              height: "6px",
              backgroundImage:
                "linear-gradient(90deg, #95DCFF 0%, #6345FF 50%, #95DCFF 100%)",
            },
          },
        },
        // Subtle order-book depth motif on right edge
        {
          type: "div",
          props: {
            style: {
              position: "absolute",
              right: "48px",
              top: "152px",
              display: "flex",
              flexDirection: "column",
              alignItems: "flex-end",
              gap: "12px",
              opacity: 0.22,
            },
            children: ladderWidths.map((w, idx) => ({
              type: "div",
              props: {
                style: {
                  width: `${w}px`,
                  height: "10px",
                  borderRadius: "3px",
                  backgroundColor: idx < 4 ? "#95DCFF" : "#8884FF",
                },
              },
            })),
          },
        },
        // Inner padded frame (flex: 1 keeps padding strictly inside 1200x630)
        {
          type: "div",
          props: {
            style: {
              flex: 1,
              display: "flex",
              flexDirection: "column",
              justifyContent: "space-between",
              padding: "52px 64px 46px 64px",
            },
            children: [
              // Header row: Logo + Category pill
              {
                type: "div",
                props: {
                  style: {
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                  },
                  children: [
                    {
                      type: "img",
                      props: {
                        src: logoDataUri,
                        width: 152,
                        height: 40,
                        style: {
                          display: "block",
                        },
                      },
                    },
                    {
                      type: "div",
                      props: {
                        style: {
                          display: "flex",
                          alignItems: "center",
                          padding: "8px 18px",
                          borderRadius: "999px",
                          border: "1px solid rgba(149, 220, 255, 0.32)",
                          backgroundColor: "rgba(99, 69, 255, 0.16)",
                          color: "#C4D7FF",
                          fontFamily: "JetBrains Mono",
                          fontSize: "16px",
                          fontWeight: 500,
                          letterSpacing: "0.08em",
                        },
                        children: category,
                      },
                    },
                  ],
                },
              },
              // Main content: Title + Description
              {
                type: "div",
                props: {
                  style: {
                    display: "flex",
                    flexDirection: "column",
                    gap: "20px",
                    maxWidth: "940px",
                  },
                  children: [
                    {
                      type: "div",
                      props: {
                        style: {
                          fontSize: `${titleFontSize}px`,
                          fontWeight: 700,
                          lineHeight: 1.12,
                          letterSpacing: "-0.025em",
                          color: "#FFFFFF",
                        },
                        children: displayTitle,
                      },
                    },
                    {
                      type: "div",
                      props: {
                        style: {
                          fontSize: "24px",
                          fontWeight: 400,
                          lineHeight: 1.45,
                          color: "#B4C0D8",
                          maxWidth: "880px",
                        },
                        children: displayDescription,
                      },
                    },
                  ],
                },
              },
              // Footer bar: Route breadcrumb + tagline
              {
                type: "div",
                props: {
                  style: {
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    paddingTop: "22px",
                    borderTop: "1px solid rgba(148, 163, 184, 0.22)",
                  },
                  children: [
                    {
                      type: "div",
                      props: {
                        style: {
                          fontFamily: "JetBrains Mono",
                          fontSize: "18px",
                          fontWeight: 500,
                          color: "#95DCFF",
                        },
                        children: truncateText(displayPath, 62),
                      },
                    },
                    {
                      type: "div",
                      props: {
                        style: {
                          fontSize: "17px",
                          fontWeight: 600,
                          color: "#7E8BA8",
                        },
                        children:
                          routePath === "/"
                            ? "github.com/monad-crypto/monte"
                            : "Rust & Python Market-Making Framework",
                      },
                    },
                  ],
                },
              },
            ],
          },
        },
      ],
    },
  };
}

export async function renderOgImagePng({
  title,
  description,
  category,
  routePath,
  siteUrl = resolveSiteUrl(),
}) {
  const { fonts, logoDataUri } = loadAssets();
  const displayHost = siteUrl.replace(/^https?:\/\//, "").replace(/\/+$/, "");

  const svg = await satori(
    buildCardElement({
      title,
      description,
      category,
      routePath,
      displayHost,
      logoDataUri,
    }),
    {
      width: OG_WIDTH,
      height: OG_HEIGHT,
      fonts,
    }
  );

  const resvg = new Resvg(svg, {
    fitTo: { mode: "width", value: OG_WIDTH },
  });
  return resvg.render().asPng();
}

export async function generateOgImages(pages, outDir, siteUrl = resolveSiteUrl()) {
  const entries = Array.from(pages.values());
  const concurrency = 8;
  let index = 0;

  async function worker() {
    while (index < entries.length) {
      const current = entries[index++];
      const png = await renderOgImagePng({
        title: current.title,
        description: current.description,
        category: current.category,
        routePath: current.routePath,
        siteUrl,
      });
      const destPath = path.join(outDir, current.ogImageRelPath);
      fs.mkdirSync(path.dirname(destPath), { recursive: true });
      fs.writeFileSync(destPath, png);
    }
  }

  await Promise.all(
    Array.from({ length: Math.min(concurrency, entries.length) }, () => worker())
  );
  return entries.length;
}
