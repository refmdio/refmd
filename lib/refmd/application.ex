defmodule Refmd.Application do
  # See https://elixir.hexdocs.pm/Application.html
  # for more information on OTP Applications
  @moduledoc false

  use Application

  @impl true
  def start(_type, _args) do
    :ok = Refmd.Cluster.start()

    children =
      [
        RefmdWeb.Telemetry,
        RefmdWeb.Metrics,
        Refmd.Repo,
        if(Application.get_env(:refmd, :start_sweeper, true),
          do:
            {AttestoPhoenix.Store.Sweeper,
             [config: AttestoPhoenix.Config.from_otp_app(:refmd), if_configured: true]}
        ),
        {DNSCluster,
         query:
           case Refmd.Cluster.mode() do
             {:dns, query} -> query
             _ -> :ignore
           end},
        {Phoenix.PubSub, name: Refmd.PubSub},
        RefmdWeb.Presence,
        if(Refmd.Cluster.mode() == :postgres, do: Refmd.Cluster.Postgres),
        Refmd.Sync.Enrollments,
        Refmd.Sync.Scopes,
        Refmd.Federation.State,
        Refmd.Federation.Blocklist,
        {Task.Supervisor, name: Refmd.Federation.TaskSupervisor},
        Refmd.Federation.ServerKeyStore,
        RefmdWeb.ChannelLimits,
        RefmdWeb.GitRelay.Limits,
        Refmd.Push,
        {Refmd.RateLimit, clean_period: :timer.minutes(10)},
        {Oban, Application.fetch_env!(:refmd, Oban)},
        # Start a worker by calling: Refmd.Worker.start_link(arg)
        # {Refmd.Worker, arg},
        # Start to serve requests, typically the last entry
        RefmdWeb.Endpoint
      ]
      |> Enum.reject(&is_nil/1)

    # See https://elixir.hexdocs.pm/Supervisor.html
    # for other strategies and supported options
    opts = [strategy: :one_for_one, name: Refmd.Supervisor]
    Supervisor.start_link(children, opts)
  end

  # Tell Phoenix to update the endpoint configuration
  # whenever the application is updated.
  @impl true
  def config_change(changed, _new, removed) do
    RefmdWeb.Endpoint.config_change(changed, removed)
    :ok
  end
end
