defmodule Refmd.Sync do
  @moduledoc """
  Storage and relay of the objects that clients exchange (`docs/sync.md`).

  Each account and each workspace is a scope with its own sequence of
  positions. Submissions to a scope are serialized by `Refmd.Sync.Scopes`, which
  evaluates them with the protocol core before storing them.
  """

  use Ash.Domain, otp_app: :refmd

  resources do
    resource Refmd.Sync.Scope
    resource Refmd.Sync.StoredObject
    resource Refmd.Sync.Guest
    resource Refmd.Sync.AttachmentChunk
    resource Refmd.Sync.TrashedResource
    resource Refmd.Sync.Publication
  end
end
