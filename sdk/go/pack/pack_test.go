package pack

import (
	"bytes"
	"testing"
)

func TestStripRefmdSectionsRejectsShortOrInvalidHeader(t *testing.T) {
	cases := [][]byte{
		nil,
		{},
		{0x00, 'a', 's', 'm'},
		{'n', 'o', 't', '-', 'w', 'a', 's', 'm'},
	}
	for _, input := range cases {
		if _, err := StripRefmdSections(input); err == nil {
			t.Fatalf("expected error for input %x, got nil", input)
		}
	}
}

func TestPackIsIdempotent(t *testing.T) {
	minimal := []byte{0x00, 'a', 's', 'm', 0x01, 0x00, 0x00, 0x00}
	opts := Options{
		ManifestJSON: []byte(`{"id":"com.example.test"}`),
		Style:        []byte("body{color:red}"),
	}
	first, err := Pack(minimal, opts)
	if err != nil {
		t.Fatalf("first Pack failed: %v", err)
	}
	second, err := Pack(first, opts)
	if err != nil {
		t.Fatalf("second Pack failed: %v", err)
	}
	if !bytes.Equal(first, second) {
		t.Fatalf("Pack is not idempotent: len %d vs %d", len(first), len(second))
	}
}
