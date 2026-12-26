defmodule Refmd.Perf.ServerBench.NifBench do
  @moduledoc false
  # Rustler NIF benchmarks (`native/refmd_nif` and `native/refmd_renderer`):
  # ML-DSA-87 S2S signing/verification, concurrent pool contention, publication
  # Markdown rendering, OG PNG rasterization, and workspace view admission.

  alias Refmd.{Protocol, Renderer}
  alias Refmd.Perf.ServerBench.Helpers
  alias Refmd.Sync.Codec
  alias RefmdWeb.Views.Publication.OG, as: PublicationOG

  def run(scenario) do
    bench_s2s_sign_and_verify()
    bench_renderer_nifs()
    bench_workspace_view_apply(scenario)
  end

  defp bench_s2s_sign_and_verify do
    {:ok, seed, pk} = Protocol.s2s_generate_signing_key()
    nonce = :crypto.strong_rand_bytes(16)
    now_ms = System.system_time(:millisecond)
    body = ~s({"workspace":"perf","resource":"doc","message":"AQID"})

    {:ok, sample_sig} =
      Protocol.s2s_sign_request(
        seed,
        "mldsa87:1",
        "perf.local",
        "peer.example",
        "PUT",
        "/_refmd/federation/v1/presence",
        now_ms,
        nonce,
        body
      )

    for _ <- 1..5 do
      {:ok, _} =
        Protocol.s2s_sign_request(
          seed,
          "mldsa87:1",
          "perf.local",
          "peer.example",
          "PUT",
          "/_refmd/federation/v1/presence",
          now_ms,
          nonce,
          body
        )

      :ok =
        Protocol.s2s_verify_request(
          pk,
          "mldsa87:1",
          "perf.local",
          "peer.example",
          "PUT",
          "/_refmd/federation/v1/presence",
          now_ms,
          nonce,
          body,
          sample_sig
        )
    end

    sign_samples =
      for _ <- 1..60 do
        Helpers.time_ms(fn ->
          {:ok, _} =
            Protocol.s2s_sign_request(
              seed,
              "mldsa87:1",
              "perf.local",
              "peer.example",
              "PUT",
              "/_refmd/federation/v1/presence",
              now_ms,
              nonce,
              body
            )
        end)
      end

    Helpers.emit(
      "server.nif_s2s_sign_request",
      "Protocol.s2s_sign_request (ML-DSA-87, warmed)",
      sign_samples,
      nil,
      %{}
    )

    verify_samples =
      for _ <- 1..60 do
        Helpers.time_ms(fn ->
          :ok =
            Protocol.s2s_verify_request(
              pk,
              "mldsa87:1",
              "perf.local",
              "peer.example",
              "PUT",
              "/_refmd/federation/v1/presence",
              now_ms,
              nonce,
              body,
              sample_sig
            )
        end)
      end

    Helpers.emit(
      "server.nif_s2s_verify_request",
      "Protocol.s2s_verify_request (ML-DSA-87, warmed)",
      verify_samples,
      nil,
      %{}
    )

    concurrent_samples =
      for _ <- 1..15 do
        Helpers.time_ms(fn ->
          1..16
          |> Enum.map(fn _ ->
            Task.async(fn ->
              {:ok, _} =
                Protocol.s2s_sign_request(
                  seed,
                  "mldsa87:1",
                  "perf.local",
                  "peer.example",
                  "PUT",
                  "/_refmd/federation/v1/presence",
                  now_ms,
                  nonce,
                  body
                )
            end)
          end)
          |> Task.await_many(15_000)
        end)
      end

    Helpers.emit(
      "server.nif_s2s_sign_concurrent_16",
      "16 concurrent Protocol.s2s_sign_request calls",
      concurrent_samples,
      nil,
      %{concurrency: 16}
    )
  end

  defp bench_renderer_nifs do
    section =
      """
      ## Architecture Section

      End-to-end encrypted **Markdown** with *inline* formatting, `code()`, and Japanese text:
      暗号化された公開ページを高速にレンダリングします。

      ```rust
      fn encrypt(key: &[u8; 32], plaintext: &[u8]) -> Vec<u8> {
          plaintext.iter().enumerate().map(|(i, b)| b ^ key[i % 32]).collect()
      }
      ```

      | Metric | Target | Notes |
      | --- | ---: | --- |
      | Open 100 KiB | 500 ms | Cached local |
      | Search 10k | 200 ms | Trigram FTS5 |

      """

    md_100k = String.duplicate(section, div(100 * 1024, byte_size(section)) + 1)
    {_html, _, _} = Renderer.render_publication(md_100k)

    pub_samples =
      for _ <- 1..15 do
        Helpers.time_ms(fn ->
          {html, _desc, toc} = Renderer.render_publication(md_100k)
          true = byte_size(html) > 10_000 and length(toc) > 10
        end)
      end

    Helpers.emit(
      "server.renderer_publication_100kib",
      "Refmd.Renderer.render_publication(100 KiB Markdown)",
      pub_samples,
      nil,
      %{bytes: byte_size(md_100k)}
    )

    pub = %{
      slug: "perf-benchmark",
      title: "RefMD Post-Quantum Architecture 暗号化ワークスペース設計",
      description:
        "Zero-knowledge collaborative Markdown workspace with ML-KEM-1024 and ML-DSA-87.",
      theme: nil,
      updated_at: DateTime.utc_now()
    }

    {:ok, _png} = PublicationOG.render_png(pub, "https://refmd.io")

    og_samples =
      for _ <- 1..10 do
        Helpers.time_ms(fn ->
          {:ok, png} = PublicationOG.render_png(pub, "https://refmd.io")
          true = byte_size(png) > 1_000
        end)
      end

    Helpers.emit(
      "server.renderer_og_png",
      "PublicationOG.render_png (1200x630 resvg + CJK/Latin)",
      og_samples,
      nil,
      %{}
    )
  end

  defp bench_workspace_view_apply(scenario) do
    steps = scenario["steps"]

    acct_views =
      steps
      |> Enum.filter(&(&1["scope"] == "account" and &1["expect"] == "ok"))
      |> Enum.reduce(%{}, fn step, acc ->
        id = Base.decode64!(step["id"])
        sub = Base.decode64!(step["submission"])
        view = Map.get_lazy(acc, id, fn -> Protocol.account_view_new(id) end)
        {:ok, _} = Protocol.account_view_apply(view, sub)
        Map.put(acc, id, view)
      end)

    ws_steps = Enum.filter(steps, &(&1["scope"] == "workspace" and &1["expect"] == "ok"))
    [first_ws | rest_ws] = ws_steps
    {:ok, [first_obj]} = Codec.decode_submission(Base.decode64!(first_ws["submission"]))
    first_encoded = Codec.encode_object(first_obj)

    content_idx =
      Enum.find_index(rest_ws, fn step ->
        {:ok, objs} = Codec.decode_submission(Base.decode64!(step["submission"]))
        Enum.any?(objs, fn {type, _} -> type in [25, 26, 41, 42] end)
      end)

    case content_idx do
      nil ->
        IO.puts("WARN: no content step in sync_scenario.json; skipping nif_workspace_view_apply")

      idx ->
        prefix = Enum.take(rest_ws, idx)
        content_sub = Base.decode64!(Enum.at(rest_ws, idx)["submission"])

        build_view = fn ->
          {:ok, view} =
            Protocol.federated_workspace_view_create(first_encoded, Map.values(acct_views))

          for step <- prefix do
            {:ok, _} =
              Protocol.federated_workspace_view_apply(view, Base.decode64!(step["submission"]))
          end

          view
        end

        v0 = build_view.()
        {:ok, [_ | _]} = Protocol.federated_workspace_view_apply(v0, content_sub)

        samples =
          for _ <- 1..40 do
            view = build_view.()

            Helpers.time_ms(fn ->
              {:ok, [_ | _]} = Protocol.federated_workspace_view_apply(view, content_sub)
            end)
          end

        Helpers.emit(
          "server.nif_workspace_view_apply",
          "Protocol.federated_workspace_view_apply (verified {:ok, _} content)",
          samples,
          nil,
          %{}
        )
    end
  end
end
