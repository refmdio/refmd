# Test Vectors

The files in this directory are copied verbatim from the sources below and are
not modified. They are used only by tests.

## Wycheproof

- Source: <https://github.com/C2SP/wycheproof>, directory `testvectors_v1`
- Commit: `c0cfeee0654850a5f407628a00381e6e685227cd`
- License: Apache License 2.0, in [wycheproof/LICENSE](wycheproof/LICENSE)

## NIST ACVP

- Source: <https://github.com/usnistgov/ACVP-Server>, directory `gen-val/json-files`
- Commit: `c719d09ba78c58c8a2083f0967c23fafb2e088bc`
- Each file is the `internalProjection.json` file of the directory with the
  same name, renamed to `<directory>.json`. Its content is unchanged.
- Notice, as published by NIST in the repository:

  > NIST-developed software is provided by NIST as a public service. You may use, copy, and distribute copies of the software in any medium, provided that you keep intact this entire notice. You may improve, modify, and create derivative works of the software or any portion of the software, and you may copy and distribute such modifications or works. Modified works should carry a notice stating that you changed the software and should note the date and nature of any such change. Please explicitly acknowledge the National Institute of Standards and Technology as the source of the software. 
  > NIST-developed software is expressly provided "AS IS." NIST MAKES NO WARRANTY OF ANY KIND, EXPRESS, IMPLIED, IN FACT, OR ARISING BY OPERATION OF LAW, INCLUDING, WITHOUT LIMITATION, THE IMPLIED WARRANTY OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE, NON-INFRINGEMENT, AND DATA ACCURACY. NIST NEITHER REPRESENTS NOR WARRANTS THAT THE OPERATION OF THE SOFTWARE WILL BE UNINTERRUPTED OR ERROR-FREE, OR THAT ANY DEFECTS WILL BE CORRECTED. NIST DOES NOT WARRANT OR MAKE ANY REPRESENTATIONS REGARDING THE USE OF THE SOFTWARE OR THE RESULTS THEREOF, INCLUDING BUT NOT LIMITED TO THE CORRECTNESS, ACCURACY, RELIABILITY, OR USEFULNESS OF THE SOFTWARE.
  > You are solely responsible for determining the appropriateness of using and distributing the software and you assume all risks associated with its use, including but not limited to the risks and costs of program errors, compliance with applicable laws, damage to or loss of data, programs or equipment, and the unavailability or interruption of operation. This software is not intended to be used in any situation where a failure could cause risk of injury or damage to property. The software developed by NIST employees is not subject to copyright protection within the United States.

The vectors are produced by the National Institute of Standards and Technology.

## IETF

- Source: <https://www.ietf.org/archive/id/draft-ietf-hpke-pq-05.txt>
- The document is subject to BCP 78 and the IETF Trust's Legal Provisions
  Relating to IETF Documents. Its copyright notice is retained in the file.
  Code components extracted from it are provided under the Revised BSD License
  as described in Section 4.e of the Trust Legal Provisions.

## SHA-256

| File | SHA-256 |
| --- | --- |
| `acvp/ML-DSA-keyGen-FIPS204.json` | `d4f2771fcb883f8cb77503b6e10416b0e2d4f7c20f5cd4998fa387a3b8ac9c8c` |
| `acvp/ML-DSA-sigGen-FIPS204.json` | `ba88872cab864233a00a440bd8702fc6592ab28c46f556d608c82e36a6b0d3b6` |
| `acvp/ML-DSA-sigVer-FIPS204.json` | `4854f7925098fab1a5d934ad9d18c7173588257fded326749977630d5fe9173a` |
| `acvp/ML-KEM-encapDecap-FIPS203.json` | `42d4cf0816c9998fd43259ffd28773944be096a94dff2140346fa3f6de75f055` |
| `acvp/ML-KEM-keyGen-FIPS203.json` | `1708c2d54d17a53577cd56694c002ef7a6687baaf05d567a077fee770a56d713` |
| `ietf/draft-ietf-hpke-pq-05.txt` | `c3afa3981c7e2aacac4912a8b58eca14a92a10c66c4fd4e9ff078195a1ac9c5d` |
| `wycheproof/aes_gcm_test.json` | `985e5ecc172e181eaf49e89508b9470dcf478002eb7e8559c707eb42dc97dfe7` |
| `wycheproof/hkdf_sha384_test.json` | `69ff6ea3657bb9c1b8cdffbbb4e7832353d08fd15c0d9997b03f7a6b180e3678` |
| `wycheproof/hmac_sha384_test.json` | `28b9776e979dd755d852ca471043ea6cedce8b15f7a28abdf6ea9efd982b43c0` |
| `wycheproof/hpke_mlkem1024_decrypt_test.json` | `877d98e4a567e0183b018d141120048c79bb90fdad331b4d9aa1eca2591cfef0` |
| `wycheproof/hpke_mlkem1024_encap_test.json` | `d25b393ef1a1375cc141b5795d81a7639bf76eeaf25da7259c78c6ee24ec228d` |
| `wycheproof/hpke_mlkem1024_sequence_test.json` | `9198094a31bacc15dd40da33509bc441bc27e40eb14237f56a4611714e15e35f` |
| `wycheproof/mldsa_87_sign_noseed_test.json` | `911e90bfc5a40e1ebed21580c079bb5e7233e6bd87a35fa285af5870ecfb79ad` |
| `wycheproof/mldsa_87_sign_seed_test.json` | `6e801c2916fee64e71cd845928513726cdbfe688ef41be4544e472e4d8742c8e` |
| `wycheproof/mldsa_87_verify_test.json` | `54adffe10f6dad7941ffd97f77ad4e5c85cb3a54d44cf5ce1c95cb1757b9ba14` |
| `wycheproof/mlkem_1024_encaps_test.json` | `da41e8daf57e40a6b334a722e3f56067817352f5583fdb2434da1a2cd611358e` |
| `wycheproof/mlkem_1024_keygen_seed_test.json` | `cd9241bf5d65a78e005866ea2c660615c17f50caa9afc2b96fd1573cc65617b5` |
| `wycheproof/mlkem_1024_semi_expanded_decaps_test.json` | `a4a7c88152df3d8d4b3f33aad584167dfaff67195cfde08aac4b981030b4d05c` |
| `wycheproof/mlkem_1024_test.json` | `17c5b764d78c05522f1980fcb41d82add573f11de5d13004ae0b83bf46d9c43a` |
