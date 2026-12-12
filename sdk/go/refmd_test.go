package refmd_test

import (
	"bytes"
	"encoding/json"
	"testing"

	refmd "github.com/refmdio/refmd/sdk/go"
	"github.com/refmdio/refmd/sdk/go/pack"
)

func TestDispatchAndNotify(t *testing.T) {
	var seenMethod string
	refmd.SetTestHost(func(req []byte) []byte {
		var parsed map[string]any
		_ = json.Unmarshal(req, &parsed)
		seenMethod, _ = parsed["method"].(string)
		return []byte(`{"result":null}`)
	})
	defer refmd.SetTestHost(nil)

	refmd.Register(func(method string, params map[string]any) (any, error) {
		if method == "command.run" {
			if err := refmd.Notify("Hello", "World"); err != nil {
				return nil, err
			}
			return map[string]any{"ok": true}, nil
		}
		return nil, refmd.NewError("not_found", "unknown: "+method)
	})

	reply := refmd.Dispatch([]byte(`{"method":"command.run","params":{}}`))
	if !bytes.Contains(reply, []byte(`"ok":true`)) {
		t.Fatalf("unexpected reply: %s", reply)
	}
	if seenMethod != "notifications.show" {
		t.Fatalf("expected notifications.show, got %q", seenMethod)
	}
}

func TestPackAppendsSections(t *testing.T) {
	bare := []byte("\x00asm\x01\x00\x00\x00")
	packed, err := pack.Pack(bare, pack.Options{
		ManifestJSON: []byte(`{"id":"com.example.go","name":"Go","version":"0.1.0","publisher":"Ex","format":1}`),
		Locales:      map[string]map[string]string{"en": {"title": "Go"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Contains(packed, []byte("refmd-plugin")) || !bytes.Contains(packed, []byte("refmd-locales")) {
		t.Fatalf("missing custom sections in packed module")
	}
}
