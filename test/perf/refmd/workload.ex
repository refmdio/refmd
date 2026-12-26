defmodule Refmd.Perf.Workload do
  @moduledoc false
  # Single deterministic workload generator shared identically by Desktop, Web
  # Layer 3 E2E scenarios, and Server NIF benchmarks.
  #
  # Provides both the multi-workspace E2E seed spec and 4 deterministic
  # Document Equivalence-Class generators parameterized by target byte size
  # (`[10 KiB, 100 KiB, 1 MiB]`):
  # - `:prose_ascii` — natural paragraphs, headings, lists, and `[[wikilinks]]`
  # - `:dense_gfm_code` — dense GFM tables, task lists, blockquotes, and multi-language fenced code
  # - `:cjk_multibyte` — 3-byte UTF-8 CJK prose, headings, and wikilinks
  # - `:heavy_frontmatter` — structured YAML frontmatter (50+ properties) + body

  @size_boundaries [10 * 1024, 100 * 1024, 1024 * 1024]
  @doc_classes [:prose_ascii, :dense_gfm_code, :cjk_multibyte, :heavy_frontmatter]

  @type doc_class :: :prose_ascii | :dense_gfm_code | :cjk_multibyte | :heavy_frontmatter

  @spec size_boundaries() :: [pos_integer()]
  def size_boundaries, do: @size_boundaries

  @spec doc_classes() :: [doc_class()]
  def doc_classes, do: @doc_classes

  @spec document(doc_class(), pos_integer()) :: String.t()
  def document(:prose_ascii, target_bytes) when is_integer(target_bytes) and target_bytes > 0 do
    header = "# Collaborative Architecture Notes\n\n"
    build_iodata([header], byte_size(header), 1, target_bytes, &prose_ascii_chunk/1)
  end

  def document(:dense_gfm_code, target_bytes)
      when is_integer(target_bytes) and target_bytes > 0 do
    header = "# GFM Tables, Tasks, and Multi-Language Code\n\n"
    build_iodata([header], byte_size(header), 1, target_bytes, &dense_gfm_code_chunk/1)
  end

  def document(:cjk_multibyte, target_bytes) when is_integer(target_bytes) and target_bytes > 0 do
    header = "# 日本語暗号化ワークスペース設計記録\n\n"
    build_iodata([header], byte_size(header), 1, target_bytes, &cjk_multibyte_chunk/1)
  end

  def document(:heavy_frontmatter, target_bytes)
      when is_integer(target_bytes) and target_bytes > 0 do
    props =
      for idx <- 1..52 do
        padded = String.pad_leading(Integer.to_string(idx), 2, "0")
        "prop_#{padded}: value_#{padded}_alpha\n"
      end

    header =
      IO.iodata_to_binary([
        "---\n",
        "title: Heavy Frontmatter Benchmark Document\n",
        "status: active\n",
        "created: 2026-01-15\n",
        "updated: 2026-12-20\n",
        "aliases:\n  - heavy-fm-primary\n  - heavy-fm-secondary\n  - heavy-fm-archive\n",
        "tags:\n  - architecture\n  - frontmatter\n  - performance\n  - metadata\n",
        props,
        "reviewers:\n  - alice\n  - bob\n  - carol\n",
        "---\n\n# Heavy Frontmatter Body\n\n"
      ])

    build_iodata([header], byte_size(header), 1, target_bytes, &heavy_frontmatter_chunk/1)
  end

  defp build_iodata(acc, size, _section, target, _chunk_fn) when size >= target do
    acc |> Enum.reverse() |> IO.iodata_to_binary()
  end

  defp build_iodata(acc, size, section, target, chunk_fn) do
    chunk = chunk_fn.(section)
    build_iodata([chunk | acc], size + byte_size(chunk), section + 1, target, chunk_fn)
  end

  defp prose_ascii_chunk(section) do
    note_id = String.pad_leading(Integer.to_string(rem(section, 200)), 4, "0")
    sub_id = String.pad_leading(Integer.to_string(rem(section, 16)), 2, "0")

    """
    ## Chapter #{section}: Design Overview

    This chapter explains local-first synchronization, encrypted snapshots, and quarterly encryption audit across [[Note #{note_id}]] and [[Subsystem #{sub_id}]].

    - Review [[Architecture Index]] for section #{section} invariants.
    - Verify incremental persistence and backlink resolution in [[Workspace Graph]].

    """
  end

  defp dense_gfm_code_chunk(section) do
    code =
      case rem(section, 3) do
        0 ->
          """
          ```rust
          pub fn transform_#{section}(buf: &[u8]) -> u64 {
              buf.iter().fold(0u64, |acc, &b| acc.wrapping_mul(31).wrapping_add(b as u64))
          }
          ```
          """

        1 ->
          """
          ```elixir
          defmodule Stage#{section} do
            def run(items), do: Enum.map(items, &(&1 * 2))
          end
          ```
          """

        _ ->
          """
          ```sql
          SELECT workspace, resource FROM documents WHERE kind = 'markdown' AND title LIKE 'Note #{section}%';
          ```
          """
      end

    """
    ## Module #{section}

    > Blockquote #{section}: deterministic benchmark stress for GFM parser, syntax highlighting, and task scanners.

    | Stage | Latency (ms) | Status | Owner |
    | --- | ---: | :---: | --- |
    | pipeline_#{section}_0 | 3 | pass | team-#{rem(section, 8)} |
    | pipeline_#{section}_1 | 6 | pending | team-#{rem(section + 1, 8)} |
    | pipeline_#{section}_2 | 9 | pass | team-#{rem(section + 2, 8)} |
    | pipeline_#{section}_3 | 12 | pending | team-#{rem(section + 3, 8)} |

    - [x] Task #{section}.1: validate `table_cell_#{section}` rendering
    - [ ] Task #{section}.2: audit `fenced_block_#{section}` tokenization

    #{code}
    """
  end

  defp cjk_multibyte_chunk(section) do
    """
    ## 第#{section}節 暗号化検索テストと同期処理

    暗号化された文書を複数端末で共同編集し、検索性能と描画遅延を継続的に計測します。関連資料は[[設計方針#{section}]]および[[会議議事録#{rem(section, 32)}]]を参照してください。

    全角文字を中心とした段落構成により、バイト境界と文字境界の違いやトライグラム索引の挙動を検証します。

    """
  end

  defp heavy_frontmatter_chunk(section) do
    meta_id = String.pad_leading(Integer.to_string(rem(section, 100)), 3, "0")

    """
    ## Metadata Section #{section}

    Structured frontmatter document body paragraph #{section} verifying `front_matter::parse_model` and metadata indexing latency across [[Meta Note #{meta_id}]].

    """
  end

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

    build_iodata([header], byte_size(header), 1, target_bytes, &large_markdown_section/1)
  end

  defp large_markdown_section(section) do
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

    """
    ## Section #{section}: Subsystem Overview

    Paragraph #{section}.1 discusses **end-to-end encryption**, *CRDT synchronization*, `LoroDoc::from_snapshot`, and quarterly encryption audit with #perf and #topic-#{rem(section, 12)} referencing [[Note #{String.pad_leading(Integer.to_string(rem(section, 40)), 4, "0")}]].

    Paragraph #{section}.2 covers post-quantum ML-KEM-1024 key encapsulation and ML-DSA-87 signatures across local-first devices.

    #{cjk}- [x] Checklist item #{section}.1 referencing `workspace_view_1`
    - [ ] Checklist item #{section}.2 referencing [guide](https://refmd.io/guide/#{section})

    #{table}#{code}
    """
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
