package pack

import (
	"bytes"
	"strings"
	"testing"
)

func TestPackIsIdempotent(t *testing.T) {
	bare := []byte{0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00}
	packed, err := Pack(bare, Options{
		ManifestJSON: []byte(`{"id":"com.example.go","version":"0.1.0","format":1}`),
		Locales:      map[string]map[string]string{"en": {"title": "Go"}},
	})
	if err != nil {
		t.Fatalf("first pack failed: %v", err)
	}
	if !bytes.Contains(packed, []byte("refmd-plugin")) || !bytes.Contains(packed, []byte("refmd-locales")) {
		t.Fatalf("expected refmd-plugin and refmd-locales sections")
	}

	repacked, err := Pack(packed, Options{
		ManifestJSON: []byte(`{"id":"com.example.go","version":"0.2.0","format":1}`),
	})
	if err != nil {
		t.Fatalf("second pack failed: %v", err)
	}
	s := string(repacked)
	if strings.Count(s, "refmd-plugin") != 1 {
		t.Fatalf("expected exactly 1 refmd-plugin section, got %d", strings.Count(s, "refmd-plugin"))
	}
	if !strings.Contains(s, "0.2.0") || strings.Contains(s, "0.1.0") {
		t.Fatalf("expected updated manifest version 0.2.0 only")
	}
	if strings.Contains(s, "refmd-locales") {
		t.Fatalf("expected old refmd-locales section to be stripped")
	}
}
