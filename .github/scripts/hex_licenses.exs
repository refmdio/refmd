# Checks the licenses of Mix dependencies against the dependency policy in
# docs/technology.md. Run from the project root after `mix deps.get`.

allowed = MapSet.new(~w(0BSD Apache-2.0 BSD-2-Clause BSD-3-Clause ISC MIT Unicode-3.0 Zlib))

# Hex reports some licenses by name rather than SPDX identifier.
aliases = %{"BSD 2-Clause" => "BSD-2-Clause", "BSD 3-Clause" => "BSD-3-Clause"}

# Dependencies fetched from Git, which carry no Hex metadata, with the license
# of the fetched revision.
reviewed_git = %{}

# Check only dependencies actually locked in mix.lock (ignoring stale directories
# left over in `deps/` from restored CI caches or branch switches).
locked_names =
  ~r/^\s*"([^"]+)":/m
  |> Regex.scan(File.read!("mix.lock"), capture: :all_but_first)
  |> List.flatten()
  |> MapSet.new()

failures =
  for dir <- File.ls!("deps"),
      MapSet.member?(locked_names, dir),
      File.dir?(Path.join("deps", dir)),
      reduce: [] do
    failures ->
      metadata = Path.join(["deps", dir, "hex_metadata.config"])

      licenses =
        if File.exists?(metadata) do
          {:ok, terms} = :file.consult(String.to_charlist(metadata))
          terms |> Map.new() |> Map.get("licenses", []) |> Enum.map(&to_string/1)
        else
          List.wrap(Map.get(reviewed_git, dir))
        end

      licenses = Enum.map(licenses, &Map.get(aliases, &1, &1))

      if licenses != [] and Enum.any?(licenses, &MapSet.member?(allowed, &1)) do
        failures
      else
        ["#{dir}: #{inspect(licenses)}" | failures]
      end
  end

case failures do
  [] ->
    IO.puts("All Mix dependency licenses are allowed.")

  failures ->
    IO.puts(
      :stderr,
      "Licenses that require review:\n  " <> Enum.join(Enum.sort(failures), "\n  ")
    )

    System.halt(1)
end
