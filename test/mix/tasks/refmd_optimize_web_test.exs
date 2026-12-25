defmodule Mix.Tasks.Refmd.OptimizeWebTest do
  use ExUnit.Case, async: false

  alias Mix.Tasks.Refmd.OptimizeWeb

  test "same-second and phx.digest level-6 .gz sidecars are replaced by smaller .gz and .br is generated" do
    tmp_dir =
      Path.join(
        System.tmp_dir!(),
        "refmd-optimize-web-test-#{System.unique_integer([:positive])}"
      )

    File.mkdir_p!(tmp_dir)
    on_exit(fn -> File.rm_rf(tmp_dir) end)

    # Structured repetitive payload (>= 16 KiB) where level-9 / 7zz beats
    # Phoenix.Digester's default level-6 `:zlib.gzip/1`.
    chunk =
      for i <- 0..511, into: <<>> do
        "function wasm_stub_#{rem(i, 17)}(a, b) { return (a + #{i}) ^ (b << #{rem(i, 7)}); }\n"
      end

    payload = String.duplicate(chunk, 4)
    assert byte_size(payload) > 64_000

    asset_path = Path.join(tmp_dir, "bundle.js")
    gz_path = asset_path <> ".gz"
    br_path = asset_path <> ".br"

    level6_gz = :zlib.gzip(payload)

    # 1. Same-second sidecar (`gz_mtime == src_mtime`): simulates `phx.digest`
    # running within the same integer POSIX second as the asset write.
    now = System.os_time(:second)
    File.write!(asset_path, payload)
    File.write!(gz_path, level6_gz)
    File.touch!(asset_path, now)
    File.touch!(gz_path, now)

    assert File.stat!(gz_path, time: :posix).mtime == File.stat!(asset_path, time: :posix).mtime
    assert File.stat!(gz_path).size == byte_size(level6_gz)

    OptimizeWeb.compress_directory!(tmp_dir)

    recompressed_gz = File.read!(gz_path)
    assert byte_size(recompressed_gz) < byte_size(level6_gz)
    assert :zlib.gunzip(recompressed_gz) == payload

    if System.find_executable("brotli") do
      assert File.regular?(br_path)
      assert File.stat!(br_path).size > 0
      assert File.stat!(br_path).size < byte_size(payload)
    end

    # 2. Later-second level-6 clobber (`gz_mtime > src_mtime`): simulates
    # `phx.digest` overwriting `.gz` several seconds after `wasm-opt` / plugin
    # compilation, followed by `mix refmd.optimize_web --compress`.
    File.write!(gz_path, level6_gz)
    File.touch!(asset_path, now - 10)
    File.touch!(gz_path, now)
    File.rm(br_path)

    assert File.stat!(gz_path, time: :posix).mtime > File.stat!(asset_path, time: :posix).mtime

    OptimizeWeb.run(["--compress", "--dir", tmp_dir])

    forced_gz = File.read!(gz_path)
    assert byte_size(forced_gz) < byte_size(level6_gz)
    assert :zlib.gunzip(forced_gz) == payload

    if System.find_executable("brotli") do
      assert File.regular?(br_path)
    end
  end

  test "export_build_env!/0 and build_env/0 are idempotent" do
    prev_rustflags = System.get_env("CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS")
    prev_sqlite = System.get_env("SQLITE_WASM_RS_FLAGS")

    on_exit(fn ->
      restore_env("CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS", prev_rustflags)
      restore_env("SQLITE_WASM_RS_FLAGS", prev_sqlite)
    end)

    System.delete_env("CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS")
    System.delete_env("SQLITE_WASM_RS_FLAGS")

    :ok = OptimizeWeb.export_build_env!()
    first = Map.new(OptimizeWeb.build_env())

    :ok = OptimizeWeb.export_build_env!()
    second = Map.new(OptimizeWeb.build_env())

    assert first == second
  end

  defp restore_env(key, nil), do: System.delete_env(key)
  defp restore_env(key, val), do: System.put_env(key, val)
end
