defmodule Mix.Tasks.Refmd.ExtensionTest do
  use ExUnit.Case, async: true

  defp write_synthetic_source!(dir, overrides \\ %{}) do
    File.mkdir_p!(Path.join(dir, "icons"))

    manifest =
      Map.merge(
        %{
          "manifest_version" => 3,
          "name" => "Synthetic Companion",
          "version" => "0.1.0",
          "background" => %{"service_worker" => "background.js", "type" => "module"},
          "action" => %{
            "default_popup" => "popup.html",
            "default_icon" => %{"32" => "icons/32x32.png"}
          },
          "icons" => %{
            "32" => "icons/32x32.png",
            "64" => "icons/64x64.png",
            "128" => "icons/128x128.png"
          },
          "content_scripts" => [%{"matches" => ["https://*/*"], "js" => ["content.js"]}]
        },
        Map.get(overrides, :manifest, %{})
      )

    File.write!(Path.join(dir, "manifest.json"), JSON.encode!(manifest))

    assets =
      Map.merge(
        %{
          "background.js" => "console.log('bg');\n",
          "content.js" => "console.log('content');\n",
          "origins.js" => "export const ORIGINS = [];\n",
          "popup.html" => "<!doctype html><title>Popup</title>\n",
          "popup.css" => "body { margin: 0; }\n",
          "popup.js" => "console.log('popup');\n",
          "icons/32x32.png" => <<137, 80, 78, 71>>,
          "icons/64x64.png" => <<137, 80, 78, 71>>,
          "icons/128x128.png" => <<137, 80, 78, 71>>
        },
        Map.get(overrides, :files, %{})
      )

    for {rel, bytes} <- assets do
      File.write!(Path.join(dir, rel), bytes)
    end
  end

  describe "package!/3" do
    test "builds Chromium and Firefox MV3 ZIP archives and normalizes zero-component labels" do
      tmp_dir =
        Path.join(System.tmp_dir!(), "refmd_ext_pkg_#{System.unique_integer([:positive])}")

      src_dir = Path.join(tmp_dir, "src")
      out_dir = Path.join(tmp_dir, "out")
      on_exit(fn -> File.rm_rf!(tmp_dir) end)

      write_synthetic_source!(src_dir)

      [chromium_zip, firefox_zip] =
        Mix.Tasks.Refmd.Extension.package!(out_dir, "v1.2.3-rc1", src_dir)

      assert String.ends_with?(chromium_zip, "refmd-extension-chromium-1.2.3-rc1.zip")
      assert String.ends_with?(firefox_zip, "refmd-extension-firefox-1.2.3-rc1.zip")

      {:ok, cr_files} = :zip.unzip(String.to_charlist(chromium_zip), [:memory])
      {:ok, ff_files} = :zip.unzip(String.to_charlist(firefox_zip), [:memory])

      cr_map = Map.new(cr_files, fn {name, bin} -> {to_string(name), bin} end)
      ff_map = Map.new(ff_files, fn {name, bin} -> {to_string(name), bin} end)

      assert Map.keys(cr_map) |> Enum.sort() == Map.keys(ff_map) |> Enum.sort()

      cr_manifest = JSON.decode!(cr_map["manifest.json"])
      ff_manifest = JSON.decode!(ff_map["manifest.json"])

      assert cr_manifest["version"] == "1.2.3"
      assert ff_manifest["version"] == "1.2.3"
      assert cr_manifest["background"]["service_worker"] == "background.js"
      assert ff_manifest["background"]["scripts"] == ["background.js"]
      assert ff_manifest["browser_specific_settings"]["gecko"]["id"] == "companion@refmd.io"

      [cr_zero, _ff_zero] =
        Mix.Tasks.Refmd.Extension.package!(out_dir, "v0.0.0-deadbeef", src_dir)

      {:ok, zero_files} = :zip.unzip(String.to_charlist(cr_zero), [:memory])

      zero_manifest =
        zero_files
        |> Map.new(fn {k, v} -> {to_string(k), v} end)
        |> Map.fetch!("manifest.json")
        |> JSON.decode!()

      assert zero_manifest["version"] == "0.1.0"
    end

    test "rejects manifest v2, empty assets, and dynamic code evaluation" do
      tmp_dir =
        Path.join(System.tmp_dir!(), "refmd_ext_bad_#{System.unique_integer([:positive])}")

      on_exit(fn -> File.rm_rf!(tmp_dir) end)

      v2_src = Path.join(tmp_dir, "v2")
      write_synthetic_source!(v2_src, %{manifest: %{"manifest_version" => 2}})

      assert_raise Mix.Error, ~r/manifest_version must be 3/, fn ->
        Mix.Tasks.Refmd.Extension.package!(Path.join(tmp_dir, "out1"), nil, v2_src)
      end

      eval_src = Path.join(tmp_dir, "eval")
      write_synthetic_source!(eval_src, %{files: %{"popup.js" => "eval('alert(1)');\n"}})

      assert_raise Mix.Error, ~r/forbidden dynamic code evaluation/, fn ->
        Mix.Tasks.Refmd.Extension.package!(Path.join(tmp_dir, "out2"), nil, eval_src)
      end

      empty_name_src = Path.join(tmp_dir, "empty_name")
      write_synthetic_source!(empty_name_src, %{manifest: %{"name" => ""}})

      assert_raise Mix.Error, ~r/extension name must be non-empty/, fn ->
        Mix.Tasks.Refmd.Extension.package!(Path.join(tmp_dir, "out3"), nil, empty_name_src)
      end

      bad_ver_src = Path.join(tmp_dir, "bad_ver")
      write_synthetic_source!(bad_ver_src, %{manifest: %{"version" => "1.2.beta"}})

      assert_raise Mix.Error, ~r/invalid extension version/, fn ->
        Mix.Tasks.Refmd.Extension.package!(Path.join(tmp_dir, "out4"), nil, bad_ver_src)
      end

      missing_asset_src = Path.join(tmp_dir, "missing_asset")
      write_synthetic_source!(missing_asset_src, %{files: %{"content.js" => ""}})

      assert_raise Mix.Error, ~r/missing or empty extension asset/, fn ->
        Mix.Tasks.Refmd.Extension.package!(Path.join(tmp_dir, "out5"), nil, missing_asset_src)
      end

      assert_raise Mix.Error, ~r/unknown options/, fn ->
        Mix.Tasks.Refmd.Extension.run(["--unknown-flag"])
      end
    end
  end
end
