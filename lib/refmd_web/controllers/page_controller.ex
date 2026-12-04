defmodule RefmdWeb.PageController do
  use RefmdWeb, :controller

  def home(conn, _params) do
    render(conn, :home)
  end
end
