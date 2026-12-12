import unittest

from refmd_plugin_sdk import pack_plugin


class PackPluginTest(unittest.TestCase):
    def test_packs_script_and_manifest(self) -> None:
        bare = b"\x00asm\x01\x00\x00\x00"
        packed = pack_plugin(
            bare,
            '{"id":"com.example.py","name":"Py","version":"0.1.0","publisher":"Ex","format":1}',
            script="import refmd\ndef handle(m, p): return None\n",
            locales={"en": {"title": "Py"}},
        )
        self.assertIn(b"refmd-plugin", packed)
        self.assertIn(b"refmd-script", packed)
        self.assertIn(b"refmd-locales", packed)


if __name__ == "__main__":
    unittest.main()
