defmodule Refmd.Sync.Guests do
  @moduledoc """
  Registration of guests through share links (`docs/sync.md`, section 9.1).
  The server checks the link's access token, revocation, expiry, and guest
  limit, which clients cannot verify (threat model, N16).
  """

  import Ecto.Query

  alias Refmd.Protocol
  alias Refmd.Repo
  alias Refmd.Sync.{Codec, ObjectType, Scopes}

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
          Ash.destroy!(guest, authorize?: false)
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
         :ok <- once(renewal_hash) do
      {:ok, hash}
    else
      _ -> {:error, :registered}
    end
  end

  @replay_ms 10 * 60 * 1000

  # Records an accepted renewal for ten minutes, twice the window of its
  # creation time, with the server's other signed requests.
  defp once(hash) do
    now = DateTime.utc_now()
    cutoff = DateTime.add(now, -@replay_ms, :millisecond)
    from(r in "server_requests", where: r.accepted_at < ^cutoff) |> Repo.delete_all()

    case Repo.insert_all("server_requests", [%{hash: hash, accepted_at: now}],
           on_conflict: :nothing
         ) do
      {1, _} -> :ok
      {0, _} -> {:error, :replayed}
    end
  end

  # Takes a place among the link's guests, serialized per link.
  defp claim(entry, workspace, link, hash) do
    Repo.transaction(fn ->
      key = "guests:" <> Base.encode16(workspace <> link)
      Repo.query!("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))", [key])

      with :ok <- check_limit(entry, workspace, link) do
        Refmd.Sync.Guest
        |> Ash.Changeset.for_create(:register, %{
          workspace: workspace,
          link: link,
          certificate: hash
        })
        |> Ash.create(authorize?: false)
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
         %{} = entry <- Enum.find(Protocol.workspace_view_state(view).links, &(&1.link == link)) do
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

  @doc "Whether `link` in `workspace` currently exists and is not revoked."
  @spec link_active?(binary(), binary()) :: boolean()
  def link_active?(workspace, link) do
    case Scopes.view(:workspace, workspace) do
      {:ok, view} when view != nil ->
        match?(
          %{revoked: false},
          Enum.find(Protocol.workspace_view_state(view).links, &(&1.link == link))
        )

      _ ->
        false
    end
  end

  @doc "The resources that the link keys of a link cover."
  @spec covered_resources(binary(), binary()) :: MapSet.t(binary())
  def covered_resources(workspace, link) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace and o.link == ^link,
      where: o.object_type == ^ObjectType.link_keys(),
      select: o.resource_ids
    )
    |> Repo.all()
    |> List.flatten()
    |> MapSet.new()
  end

  @doc "The links whose link keys cover any of `resources`."
  @spec covering_links(binary(), MapSet.t(binary())) :: MapSet.t(binary())
  def covering_links(workspace, resources) do
    resources = MapSet.to_list(resources)

    from(o in "objects",
      where:
        o.scope_kind == "workspace" and o.scope_id == ^workspace and
          o.object_type == ^ObjectType.link_keys(),
      where: fragment("? && ?", o.resource_ids, type(^resources, {:array, :binary})),
      select: o.link
    )
    |> Repo.all()
    |> MapSet.new()
  end
end
