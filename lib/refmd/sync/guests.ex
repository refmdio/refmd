defmodule Refmd.Sync.Guests do
  @moduledoc """
  Registration of guests through share links (`docs/sync.md`, section 9.1).
  The server checks the link's access token, revocation, expiry, and guest
  limit, which clients cannot verify (threat model, N16).
  """

  import Ecto.Query

  alias Refmd.Protocol
  alias Refmd.Repo
  alias Refmd.Sync.{Codec, Guest, ObjectType, Scopes}

  require ObjectType

  @doc """
  Registers the guest whose encoded `GuestCertificate` is `certificate` with
  the link's 32-byte access token. Returns the guest certificate hash.

  A guest registered before renews its registration with `renewal`, an
  encoded `GuestRenewal` signed with the key of its certificate (wire format,
  section 7.3), each accepted once. Certificates are visible to members and to
  other guests, so a certificate alone does not identify its guest, and a
  token it was given before does not either.
  """
  @spec register(binary(), binary(), binary(), binary(), binary() | nil) ::
          {:ok, binary()}
          | {:error, :not_found | :revoked | :expired | :full | :invalid | :registered}
  def register(workspace, link, access_token, certificate, renewal \\ nil) do
    with {:ok, entry} <- find_link(workspace, link),
         :ok <- check_token(entry, access_token),
         :ok <- check_open(entry),
         hash when is_binary(hash) <-
           Protocol.guest_certificate_hash(certificate) || {:error, :invalid},
         :new <- registered(workspace, link, hash, certificate, renewal),
         {:ok, guest} <- claim(entry, workspace, link, hash) do
      # The certificate is evaluated and stored after the guest holds a place
      # within the link's limit, and the place is released if it is refused.
      case store_certificate(workspace, link, certificate) do
        {:ok, ^hash} ->
          {:ok, hash}

        _ ->
          Repo.delete!(guest)
          {:error, :invalid}
      end
    end
  end

  @doc """
  The level and expiry of a link, which a guest's certificate states, for the
  holder of its access token (`docs/sync.md`, section 9.1).
  """
  @spec link(binary(), binary(), binary()) ::
          {:ok, %{level: String.t(), expires: integer() | nil}}
          | {:error, :not_found | :revoked | :expired | :invalid}
  def link(workspace, link, access_token) do
    with {:ok, entry} <- find_link(workspace, link),
         :ok <- check_token(entry, access_token),
         :ok <- check_open(entry) do
      {:ok, %{level: to_string(entry.level), expires: entry.expires}}
    end
  end

  # A guest registered before renews its registration, without taking
  # another place, if it signs a renewal with its certificate's key.
  defp registered(workspace, link, hash, certificate, renewal) do
    exists? =
      from(g in "guests",
        where: g.workspace == ^workspace and g.link == ^link and g.certificate == ^hash
      )
      |> Repo.exists?()

    cond do
      not exists? -> :new
      is_binary(renewal) -> renew(hash, certificate, renewal)
      true -> {:error, :registered}
    end
  end

  # The renewal names this certificate, its link, and its workspace, was
  # signed with its key within five minutes of the server's clock, and has
  # not been used before.
  defp renew(hash, certificate, renewal) do
    with {:ok, renewal_hash} <-
           Protocol.guest_renewal_check(renewal, certificate, Refmd.Clock.now_ms()),
         :ok <- Refmd.Sync.ServerRequests.record_once(renewal_hash) do
      {:ok, hash}
    else
      _ -> {:error, :registered}
    end
  end

  # Takes a place among the link's guests, serialized per link.
  defp claim(entry, workspace, link, hash) do
    Repo.transaction(fn ->
      key = "guests:" <> Base.encode16(workspace <> link)
      Repo.query!("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))", [key])

      with :ok <- check_limit(entry, workspace, link) do
        %Guest{}
        |> Guest.changeset(%{
          workspace: workspace,
          link: link,
          certificate: hash
        })
        |> Repo.insert()
        |> case do
          {:ok, guest} -> guest
          {:error, _} -> Repo.rollback(:full)
        end
      else
        {:error, reason} -> Repo.rollback(reason)
      end
    end)
  end

  @doc "The active (non-revoked, non-expired) link entry for `workspace` and `link`."
  @spec active_link(binary(), binary()) ::
          {:ok, map()} | {:error, :not_found | :revoked | :expired}
  def active_link(workspace, link) do
    with {:ok, entry} <- find_link(workspace, link),
         :ok <- check_open(entry) do
      {:ok, entry}
    end
  end

  defp find_link(workspace, link) do
    with {:ok, view} when view != nil <- Scopes.view(:workspace, workspace),
         %{deleted: false, links: links} <- Protocol.federated_workspace_view_state(view),
         %{} = entry <- Enum.find(links, &(&1.link == link)) do
      {:ok, entry}
    else
      _ -> {:error, :not_found}
    end
  end

  defp check_token(entry, <<_::256>> = token) do
    if Plug.Crypto.secure_compare(Protocol.access_token_hash(token), entry.access_token),
      do: :ok,
      else: {:error, :not_found}
  end

  defp check_token(_entry, _token), do: {:error, :invalid}

  defp check_open(%{revoked: true}), do: {:error, :revoked}

  defp check_open(%{expires: expires}) when is_integer(expires) do
    if Refmd.Clock.now_ms() < expires, do: :ok, else: {:error, :expired}
  end

  defp check_open(_entry), do: :ok

  defp check_limit(%{guest_limit: nil}, _workspace, _link), do: :ok

  defp check_limit(%{guest_limit: limit}, workspace, link) do
    count =
      Repo.one(
        from(g in "guests", where: g.workspace == ^workspace and g.link == ^link, select: count())
      )

    if count < limit, do: :ok, else: {:error, :full}
  end

  defp store_certificate(workspace, link, certificate) do
    submission = Codec.encode_submission([{ObjectType.guest_certificate(), certificate}])

    with {:ok, [position]} <- Scopes.submit(:workspace, workspace, submission, nil),
         %{recipient_guest: hash, link: ^link} <- stored(workspace, position) do
      {:ok, hash}
    else
      _ -> {:error, :invalid}
    end
  end

  defp stored(workspace, position) do
    Repo.one(
      from(o in "objects",
        where:
          o.scope_kind == "workspace" and o.scope_id == ^workspace and o.position == ^position,
        select: %{recipient_guest: o.recipient_guest, link: o.link}
      )
    )
  end

  @doc "Whether `link` in `workspace` currently exists, is not revoked, and has not expired."
  @spec link_active?(binary(), binary()) :: boolean()
  def link_active?(workspace, link) do
    match?({:ok, _}, active_link(workspace, link))
  end

  @doc "The resources that the link keys of a link cover."
  @spec covered_resources(binary(), binary()) :: MapSet.t(binary())
  def covered_resources(workspace, link) do
    link_types = [ObjectType.link_keys(), ObjectType.link_keys_v2()]

    from(o in "objects",
      where:
        o.scope_kind == "workspace" and o.scope_id == ^workspace and
          not is_nil(o.link) and o.link == ^link and is_nil(o.deleted_at),
      where: o.object_type in ^link_types,
      select: o.resource_ids
    )
    |> Repo.all()
    |> List.flatten()
    |> MapSet.new()
  end

  @doc "The links whose link keys cover any of `resources`."
  @spec covering_links(binary(), MapSet.t(binary())) :: MapSet.t(binary())
  def covering_links(workspace, resources) do
    case MapSet.to_list(resources) do
      [] ->
        MapSet.new()

      resource_list ->
        link_types = [ObjectType.link_keys(), ObjectType.link_keys_v2()]

        from(o in "objects",
          where:
            o.scope_kind == "workspace" and o.scope_id == ^workspace and
              o.object_type in ^link_types and not is_nil(o.link) and is_nil(o.deleted_at),
          where: fragment("? && ?", o.resource_ids, type(^resource_list, {:array, :binary})),
          select: o.link
        )
        |> Repo.all()
        |> MapSet.new()
    end
  end

  @doc "Builds the resource and link coverage map for a share link."
  @spec link_coverage(binary(), binary()) :: %{
          resources: MapSet.t(binary()),
          links: MapSet.t(binary()),
          link: binary()
        }
  def link_coverage(workspace, link) do
    resources = covered_resources(workspace, link)

    %{
      resources: resources,
      links: covering_links(workspace, resources),
      link: link
    }
  end

  @doc "Whether a workspace object row is visible to `guest` under `coverage`."
  @spec visible?(map(), map(), map()) :: boolean()
  def visible?(coverage, guest, row) do
    case row.object_type do
      type when type in [ObjectType.authorization_entry(), ObjectType.authorization_entry_v2()] ->
        true

      # The link keys of every link that covers a resource of this link, so
      # that the guest can verify what the guests of those links sign.
      type when type in [ObjectType.link_keys(), ObjectType.link_keys_v2()] ->
        MapSet.member?(coverage.links, row.link)

      type when type in [ObjectType.resource_keys(), ObjectType.resource_keys_v2()] ->
        Enum.any?(row.resource_ids, &MapSet.member?(coverage.resources, &1))

      type
      when type in [
             ObjectType.guest_certificate(),
             ObjectType.guest_profile(),
             ObjectType.guest_profile_v2()
           ] ->
        MapSet.member?(coverage.links, row.link)

      type when type in [ObjectType.guest_key_delivery(), ObjectType.guest_key_delivery_v2()] ->
        row.recipient_guest == guest.certificate

      type when type in ObjectType.guest_content_types() ->
        MapSet.member?(coverage.resources, row.resource_id)

      _ ->
        false
    end
  end

  @doc "Expands resource key batches into Merkle excerpts covering `coverage.resources`."
  @spec expand_for_guest(map(), map()) :: [map()]
  def expand_for_guest(coverage, %{object_type: ObjectType.resource_keys()} = row) do
    row.bytes
    |> Protocol.resource_key_excerpts(MapSet.to_list(coverage.resources))
    |> Enum.map(&%{row | object_type: ObjectType.resource_key_excerpt(), bytes: &1})
  end

  def expand_for_guest(coverage, %{object_type: ObjectType.resource_keys_v2()} = row) do
    row.bytes
    |> Protocol.resource_key_excerpts_v2(MapSet.to_list(coverage.resources))
    |> Enum.map(&%{row | object_type: ObjectType.resource_key_excerpt_v2(), bytes: &1})
  end

  def expand_for_guest(_coverage, row), do: [row]
end
