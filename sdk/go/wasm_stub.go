//go:build !wasip1

package refmd

var testHost func([]byte) []byte

// SetTestHost installs a mock host callback for native `go test` runs.
func SetTestHost(fn func([]byte) []byte) {
	testHost = fn
}

func invokeHost(request []byte) []byte {
	if testHost != nil {
		return testHost(request)
	}
	return []byte(`{"error":{"code":"failed","message":"no host outside wasip1"}}`)
}
