defmodule Refmd.Perf.Workload do
  @moduledoc false
  # Single deterministic workload generator shared identically by BOTH Desktop
  # and Web Layer 3 E2E scenarios.
  #
  # Generates realistic, non-empty multi-workspace content:
  # - 3 workspaces (primary 200/1000 docs, secondary 40 docs, tertiary 10 docs)
  # - 5 folders (all expanded & paint-verified)
  # - 80/100 KiB large note with YAML frontmatter, CJK paragraphs, Markdown
  #   tables, fenced Rust code blocks, mermaid diagram, math block, wikilinks
  # - 30 trashed docs, 15+ CRDT history revisions, comments, bookmarks

  @spec large_markdown_doc(pos_integer()) :: String.t()
  def large_markdown_doc(target_bytes \\ 80 * 1024) do
    header = """
    ---
    title: Performance Benchmark Note
    status: in-progress
    tags:
      - architecture
      - performance
      - perf
    priority: 2
    ---

    # Performance Benchmark Document

    Cross-reference: [[Overview Note]] and [[Architecture Summary]].

    ```mermaid
    graph TD
      Client[GPUI Client] --> Engine[SQLCipher + Loro Engine]
      Engine --> Sync[WebSocket Live Sync]
      Sync --> Server[Phoenix ScopeServer]
      Server --> Postgres[(PostgreSQL)]
    ```

    $$
    \\mathrm{Latency}_{p95} = T_{\\text{encrypt}} + T_{\\text{sync}} + T_{\\text{layout}}
    $$

    """

    build_sections(header, 1, target_bytes)
  end

  defp build_sections(acc, _section, target) when byte_size(acc) >= target, do: acc

  defp build_sections(acc, section, target) do
    cjk =
      if rem(section, 4) == 0 do
        "暗号化検索テスト: 暗号化された文書を共同で編集し、検索性能とフレーム描画時間を計測します。\n\n"
      else
        ""
      end

    table =
      if rem(section, 5) == 0 do
        """
        | Component | Latency | Notes |
        | --- | ---: | --- |
        | Stage #{section}.1 | 4 ms | Encrypted sync step 1 |
        | Stage #{section}.2 | 8 ms | Encrypted sync step 2 |
        | Stage #{section}.3 | 12 ms | Encrypted sync step 3 |

        """
      else
        ""
      end

    code =
      if rem(section, 3) == 0 do
        """
        ```rust
        pub fn process_section_#{section}(input: &[u8], limit: usize) -> Vec<u8> {
            let mut out = Vec::with_capacity(input.len().min(limit));
            for (idx, &byte) in input.iter().enumerate() {
                if idx >= limit { break; }
                out.push(byte ^ 0x5A);
            }
            out
        }
        ```

        """
      else
        ""
      end

    chunk = """
    ## Section #{section}: Subsystem Overview

    Paragraph #{section}.1 discusses **end-to-end encryption**, *CRDT synchronization*, `LoroDoc::from_snapshot`, and quarterly encryption audit with #perf and #topic-#{rem(section, 12)} referencing [[Note #{String.pad_leading(Integer.to_string(rem(section, 40)), 4, "0")}]].

    Paragraph #{section}.2 covers post-quantum ML-KEM-1024 key encapsulation and ML-DSA-87 signatures across local-first devices.

    #{cjk}- [x] Checklist item #{section}.1 referencing `workspace_view_1`
    - [ ] Checklist item #{section}.2 referencing [docs](https://refmd.io/docs/#{section})

    #{table}#{code}
    """

    build_sections(acc <> chunk, section + 1, target)
  end

  @spec spec(boolean()) :: map()
  def spec(full?) do
    target_bytes = if full?, do: 100 * 1024, else: 80 * 1024
    doc_count = if full?, do: 1_000, else: 200

    %{
      doc_count: doc_count,
      secondary_doc_count: 40,
      tertiary_doc_count: 10,
      trashed_count: 30,
      history_revisions: 15,
      large_title: "Large Benchmark Note",
      large_body: large_markdown_doc(target_bytes),
      small_body:
        "# Quick Note\n\nEncrypted local-first note with 暗号化検索テスト, #perf, and [[Large Benchmark Note]].\n",
      query_a: "encryption audit",
      query_b: "暗号化検索"
    }
  end
end
