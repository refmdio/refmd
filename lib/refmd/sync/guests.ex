defmodule Refmd.Sync.Guests do
  @moduledoc """
  Registration of guests through share links (`docs/sync.md`, section 9.1).
  The server checks the link's access token, revocation, expiry, and guest
  limit, which clients cannot verify (threat model, N16).
  """

  import Ecto.Query

  alias Refmd.Protocol
  alias Refmd.Repo
  alias Refmd.Sync.{Codec, Scopes}

  @guest_certificate 22

  @doc """
  Registers the guest whose encoded `GuestCertificate` is `certificate` with
  the link's 32-byte access token. Returns the guest certificate hash.

  A guest registered before renews its registration with `previous`, the
  guest it proved to be with an earlier guest token. Certificates are visible
  to members and to other guests, so a certificate alone does not identify
  its guest.
  """
  @spec register(binary(), binary(), binary(), binary(), {binary(), binary(), binary()} | nil) ::
          {:ok, binary()}
          | {:error, :not_found | :revoked | :expired | :full | :invalid | :registered}
  def register(workspace, link, access_token, certificate, previous \\ nil) do
    with {:ok, entry} <- find_link(workspace, link),
         :ok <- check_token(entry, access_token),
         :ok <- check_open(entry),
         hash when is_binary(hash) <-
           Protocol.guest_certificate_hash(certificate) || {:error, :invalid},
         :new <- registered(workspace, link, hash, previous),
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
  # another place, if it shows an earlier token of the same guest.
  defp registered(workspace, link, hash, previous) do
    exists? =
      from(g in "guests",
        where: g.workspace == ^workspace and g.link == ^link and g.certificate == ^hash
      )
      |> Repo.exists?()

    cond do
      not exists? -> :new
      previous == {workspace, link, hash} -> {:ok, hash}
      true -> {:error, :registered}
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
    if System.system_time(:millisecond) < expires, do: :ok, else: {:error, :expired}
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
    submission = Codec.encode_submission([{@guest_certificate, certificate}])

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

  @doc "The resources that the link keys of a link cover."
  @spec covered_resources(binary(), binary()) :: MapSet.t(binary())
  def covered_resources(workspace, link) do
    from(o in "objects",
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace and o.link == ^link,
      where: o.object_type == 21,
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
      where: o.scope_kind == "workspace" and o.scope_id == ^workspace and o.object_type == 21,
      where: fragment("? && ?", o.resource_ids, type(^resources, {:array, :binary})),
      select: o.link
    )
    |> Repo.all()
    |> MapSet.new()
  end
end
