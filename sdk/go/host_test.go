package refmd_test

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"

	refmd "github.com/refmdio/refmd/sdk/go"
)

func TestHostWrappersCoverAllHostAPIMethods(t *testing.T) {
	rawSpec, err := os.ReadFile(filepath.Join("..", "host-api.json"))
	if err != nil {
		t.Fatalf("read host-api.json: %v", err)
	}
	var spec struct {
		Methods []struct {
			Name string `json:"name"`
		} `json:"methods"`
	}
	if err := json.Unmarshal(rawSpec, &spec); err != nil {
		t.Fatalf("parse host-api.json: %v", err)
	}

	called := map[string]bool{}
	refmd.SetTestHost(func(req []byte) []byte {
		var parsed struct {
			Method string `json:"method"`
		}
		if err := json.Unmarshal(req, &parsed); err != nil {
			t.Errorf("invalid host request JSON: %v", err)
		}
		called[parsed.Method] = true
		if parsed.Method == "attachment.delete" {
			return []byte(`{"result":{"deleted":true}}`)
		}
		return []byte(`{"result":null}`)
	})
	defer refmd.SetTestHost(nil)

	text := "updated"
	val := "secret"
	cur := uint64(1)
	tot := uint64(5)

	_, _ = refmd.TimeNow()
	_, _ = refmd.TimeOffset()
	_, _ = refmd.DocumentsList("ws1")
	_, _ = refmd.DocumentsQuery(refmd.DocumentQuery{Workspace: "ws1"})
	_, _ = refmd.DocumentGet("doc1")
	_, _ = refmd.DocumentCreate(refmd.CreateDocument{Workspace: "ws1", Title: "Note"})
	_ = refmd.DocumentEdit(refmd.EditDocument{Document: "doc1", Text: &text})
	_ = refmd.DocumentRename("doc1", "Renamed")
	_ = refmd.DocumentMove("doc1", nil)
	_ = refmd.DocumentDelete("doc1")
	_, _ = refmd.Search(refmd.SearchQuery{Query: "hello"})
	_, _ = refmd.LinksOutgoing("doc1")
	_, _ = refmd.LinksBacklinks("doc1")
	limit := 10
	_, _ = refmd.HistoryList("doc1", &limit)
	_, _ = refmd.HistoryGet("doc1", "0000000000000001:0")
	_, _ = refmd.CommentsList("doc1")
	_, _ = refmd.CommentsCreate(refmd.CreateComment{Document: "doc1", Text: "Nice"})
	_, _ = refmd.CommentsResolve("doc1", "thr1", true)
	_, _ = refmd.FoldersList("ws1")
	_, _ = refmd.FolderCreate("ws1", "Folder", nil)
	_ = refmd.FolderRename("f1", "Renamed")
	_ = refmd.FolderMove("f1", nil)
	_ = refmd.FolderDelete("f1")
	_, _ = refmd.AttachmentsList("doc1")
	_, _ = refmd.AttachmentGet("att1")
	_, _ = refmd.AttachmentCreate(refmd.CreateAttachment{
		Document: "doc1", Name: "a.png", Type: "image/png", Content: "AA==",
	})
	deleted, err := refmd.AttachmentDelete("att1")
	if err != nil || !deleted {
		t.Fatalf("expected attachment delete true, got %v (%v)", deleted, err)
	}
	_, _ = refmd.DataGet(refmd.DataPlace{Workspace: "ws1"})
	_ = refmd.DataSet(refmd.DataPlace{Workspace: "ws1"}, map[string]any{"count": 1})
	_ = refmd.DataPatch(refmd.DataPlace{Workspace: "ws1"}, []map[string]any{
		{"op": "set", "path": []string{"count"}, "value": 2},
	})
	_, _ = refmd.CredentialGet("token")
	_ = refmd.CredentialSet("token", &val)
	_, _ = refmd.Fetch(refmd.FetchRequest{URL: "https://example.com"})
	_, _ = refmd.NetworkStream(refmd.StreamRequest{URL: "http://localhost:11434/api/chat", Format: "lines"})
	_ = refmd.NetworkCancel("stream-1")
	_, _ = refmd.SettingsGet()
	_ = refmd.SettingsSet(map[string]any{"enabled": true})
	_ = refmd.WorkspaceOpen(refmd.OpenTarget{Document: "doc1"})
	_, _ = refmd.WorkspaceTabs()
	_, _ = refmd.CommandsList()
	_ = refmd.CommandsRun("new_tab")
	_ = refmd.ViewUpdate("inst1", []any{})
	delay := uint64(100)
	_ = refmd.ViewTimer("inst1", "tick", &delay, true)
	_ = refmd.ViewPresence("inst1", map[string]any{"x": 10})
	_ = refmd.Notify("Hello", "Body")
	_ = refmd.ProgressSet("Syncing", &cur, &tot)
	_ = refmd.ProgressClear()

	for _, m := range spec.Methods {
		if !called[m.Name] {
			t.Errorf("missing Go SDK wrapper call for host API method %q", m.Name)
		}
	}
}
