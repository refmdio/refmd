# Wire Format

This document specifies the exact encoding of every structure that RefMD
clients sign, encrypt, hash, or exchange through the server, and the exact
inputs of every cryptographic operation. The keys and protocols are described
in the [key hierarchy](key-hierarchy.md), the algorithms in
[Cryptographic Algorithms](algorithms.md), and the permission rules in
[Authorization](../security/authorization.md).

## 1. Conventions

Structures are written in the presentation language of TLS 1.3 (RFC 8446,
Section 3), with the following rules:

- Integers are unsigned and big-endian.
- `opaque name[n]` is a fixed-length byte string of *n* bytes.
- `T name<floor..ceiling>` is a variable-length vector prefixed by its length in
  bytes. The prefix is 1, 2, or 4 bytes: the smallest of these that can
  represent *ceiling*.
- `optional<T>` is encoded as `struct { uint8 present; select (present) { case
  0: struct {}; case 1: T value; }; }`.
- Enumerations are `uint16` unless stated otherwise.
- Text is UTF-8.

**Canonical decoding.** A decoder rejects an input that contains an unknown
enumeration value, a `present` byte other than 0 or 1, a vector length outside
its bounds or not a multiple of its element size, a field whose length differs
from the size required by its suite (section 2), or bytes after the end of the
structure. Every value therefore has exactly one encoding, and signatures and
hashes are computed over that encoding.

**Size limit.** A decoder rejects any top-level structure larger than 8 MiB.

## 2. Common Types

```
opaque Id[16];            /* random, from the system random number generator */
opaque Hash[48];          /* SHA-384 output */
uint64 Timestamp;         /* milliseconds since 1970-01-01T00:00:00Z */
opaque Label<1..255>;     /* ASCII, from section 10 */

struct {
    uint16 suite;                       /* signature suite */
    opaque key<1..2^16-1>;
} SignaturePublicKey;

struct {
    uint16 suite;                       /* key encapsulation suite */
    opaque key<1..2^16-1>;
} KemPublicKey;

struct {
    uint16 suite;                       /* signature suite */
    opaque value<1..2^16-1>;
} Signature;

struct {
    uint16 suite;                       /* key encapsulation suite */
    opaque enc<1..2^16-1>;
    opaque ciphertext<16..2^32-1>;
} HpkeCiphertext;

struct {
    uint16 suite;                       /* content encryption suite */
    Hash sender_certificate;
    uint32 generation;
    opaque nonce<1..255>;
    opaque ciphertext<16..2^32-1>;      /* includes the authentication tag */
} AeadCiphertext;

struct {
    uint64 sequence;
    Hash entry;
} AuthorizationRef;

struct {
    Hash certificate;                   /* the signer's device or guest
                                           certificate hash */
    uint64 account_sequence;            /* latest record of the signer's account
                                           log verified by the signer; 0 for
                                           guests */
    AuthorizationRef authorization;     /* latest authorization state verified
                                           by the signer */
} Signer;
```

Sizes required by suite `0x0001` of each suite type:

| Field | Size in bytes |
| --- | --- |
| `SignaturePublicKey.key` | 2,592 |
| `Signature.value` | 4,627 |
| `KemPublicKey.key` | 1,568 |
| `HpkeCiphertext.enc` | 1,568 |
| `AeadCiphertext.nonce` | 12 |

A zero `Hash` (48 zero bytes) appears only where this document allows it. The
`Id` consisting of 16 zero bytes is reserved for the owner role.

## 3. Cryptographic Operations

### 3.1 Labeled inputs

```
struct {
    Label label;
    opaque context<0..2^32-1>;          /* the encoding of a structure */
} LabeledInput;
```

*LabeledInput(L, X)* denotes the encoding of `LabeledInput` with label *L* and
the encoding of structure *X* as context.

### 3.2 Operations

| Operation | Definition |
| --- | --- |
| *Hash(L, X)* | SHA-384(*LabeledInput(L, X)*) |
| *Derive(K, L, X, n)* | HKDF-SHA384 with a zero-length salt, input keying material *K*, `info` = *LabeledInput(L, X)*, output length *n* |
| *Sign(sk, L, X)* | ML-DSA-87 signing of message *encode(X)* with context string *L* (FIPS 204, Algorithm 2) |
| *Verify(pk, L, X, s)* | ML-DSA-87 verification of *s* on *encode(X)* with context string *L* (FIPS 204, Algorithm 3) |
| *Seal(pk, L, X, p)* | HPKE single-shot base mode with suite `0x0001`, `info` = *LabeledInput(L, X)*, empty `aad`, plaintext *p* |
| *Encrypt(K, L, X, p)* | AES-256-GCM under the sender key *SenderKey(K, L, c, g)*, a random 96-bit nonce, associated data *LabeledInput(L, X)*, plaintext *p*, where *c* and *g* are the sender's certificate hash and current generation |

```
struct {
    Label purpose;
    Hash certificate;
    uint32 generation;
} SenderKeyContext;
```

*SenderKey(K, L, c, g)* = *Derive(K, `refmd.v1.sender-key`, SenderKeyContext
{L, c, g}, 32)*. Each sender keeps, for each base key *K* and label *L*, a
count of encryptions under its current generation, and increments the
generation before the count reaches 2<sup>31</sup>.

**Signed structures.** *Signed T* denotes `struct { T tbs; Signature
signature; }`, where `signature` is *Sign(sk, L, tbs)* with the signer and label
specified for *T*.

### 3.3 Key generation from seeds

- An ML-DSA-87 key pair is generated from a 32-byte seed ξ by
  ML-DSA.KeyGen_internal (FIPS 204, Algorithm 6).
- An ML-KEM-1024 key pair is generated from a 64-byte seed *d* ‖ *z* by
  ML-KEM.KeyGen_internal (FIPS 203, Algorithm 16).

## 4. Derived Values

| Value | Input | Label | Context | Length |
| --- | --- | --- | --- | --- |
| Workspace metadata key | workspace key of epoch *e* | `refmd.v1.workspace-metadata-key` | `WorkspaceEpoch` | 32 |
| Content key | resource key of version *v* | `refmd.v1.content-key` | `ResourceVersion` | 32 |
| Metadata key | resource key of version *v* | `refmd.v1.metadata-key` | `ResourceVersion` | 32 |
| Attachment key | resource key of version *v* | `refmd.v1.attachment-key` | `ResourceVersion` | 32 |
| Comment key | resource key of version *v* | `refmd.v1.comment-key` | `ResourceVersion` | 32 |
| Presence key | resource key of version *v* | `refmd.v1.presence-key` | `ResourceVersion` | 32 |
| Recovery key pair seed | recovery key | `refmd.v1.recovery-seed` | `AccountId` | 64 |
| Link wrapping key | share link secret | `refmd.v1.link-wrapping-key` | `LinkId` | 32 |
| Link grant key seed | share link secret | `refmd.v1.link-grant-key` | `LinkId` | 32 |
| Link access token | share link secret | `refmd.v1.link-access-token` | `LinkId` | 32 |
| Account preferences key | device certification key seed | `refmd.v1.account-preferences-key` | `PreferencesContext` | 32 |

```
struct { Id workspace; uint64 epoch; } WorkspaceEpoch;
struct { Id workspace; Id resource; uint64 version; } ResourceVersion;
struct { Id account; } AccountId;
struct { Id workspace; Id link; } LinkId;
struct { Id account; uint64 authority_generation; } PreferencesContext;
```

| Value | Definition |
| --- | --- |
| Account fingerprint | *Hash(`refmd.v1.account-fingerprint`, identity key as `SignaturePublicKey`)* |
| Account record hash | *Hash(`refmd.v1.account-record-hash`, `AccountRecord`)* |
| Device certificate hash | the account record hash of the record that contains the certificate |
| Authorization entry hash | *Hash(`refmd.v1.authorization-entry-hash`, `AuthorizationEntry`)* |
| Guest certificate hash | *Hash(`refmd.v1.guest-certificate-hash`, `GuestCertificate`)* |
| Access token hash | *Hash(`refmd.v1.link-access-token-hash`, `AccessToken`)*, where `struct { opaque token[32]; } AccessToken` |
| CRDT peer identifier | the first 8 bytes, as a big-endian integer, of *Hash(`refmd.v1.crdt-peer`, `PeerContext`)*, where `struct { Id resource; Hash certificate; } PeerContext` |
| Workspace key check | *Hash(`refmd.v1.workspace-key-check`, `WorkspaceKeyCheck`)*, where `struct { WorkspaceEpoch epoch; opaque key[32]; } WorkspaceKeyCheck` |
| Resource key check | *Hash(`refmd.v1.resource-key-check`, `ResourceKeyCheck`)*, where `struct { ResourceVersion version; opaque key[32]; } ResourceKeyCheck` |

## 5. Account Log

```
enum {
    authority(1), device_certificate(2), device_revocation(3),
    account_encryption_key(4), recovery_key(5), home_server(6)
} AccountRecordType;

struct {
    uint16 version = 1;
    Id account;
    uint64 sequence;                    /* 0 for the first record */
    Hash previous;                      /* zero for the first record */
    Timestamp created;
    AccountRecordType type;
    select (type) {
        case authority:              AuthorityRecord;
        case device_certificate:     DeviceCertificate;
        case device_revocation:      DeviceRevocation;
        case account_encryption_key: KeyRecord;
        case recovery_key:           KeyRecord;
        case home_server:            HomeServerRecord;
    } body;
} AccountRecordContent;

Signed AccountRecordContent AccountRecord;

struct {
    uint32 generation;
    SignaturePublicKey identity_key;
    SignaturePublicKey certification_key;
} AuthorityRecord;

struct {
    opaque server_name<1..255>;         /* logical federation home server */
} HomeServerRecord;

enum { full(1), restricted(2) } DeviceKind;

struct {
    Id workspace;
    optional<Id> resource;              /* absent: the whole workspace */
    uint16 permissions;                 /* section 6.2 */
} ScopeEntry;

struct {
    Id device;
    SignaturePublicKey signing_key;
    KemPublicKey encryption_key;
    DeviceKind kind;
    select (kind) {
        case full:       struct {};
        case restricted: ScopeEntry scope<0..2^16-1>;
    };
    opaque name<0..255>;                /* the description of the device's
                                           EnrollmentRequest; may be empty */
} DeviceCertificate;

struct { Id device; Hash certificate; } DeviceRevocation;

struct { uint32 generation; KemPublicKey key; } KeyRecord;
```

`previous` is the account record hash of the preceding record. The first record
is an authority record with generation 0, and every authority record carries
the same `identity_key`. Generations of each record type start at 0 and
increase by one.

| Record type | Signed by | Label |
| --- | --- | --- |
| `authority` | account identity key | `refmd.v1.authority-record` |
| `device_certificate` | current device certification key | `refmd.v1.device-certificate` |
| `device_revocation` | current device certification key | `refmd.v1.device-revocation` |
| `account_encryption_key` | current device certification key | `refmd.v1.account-encryption-key` |
| `recovery_key` | current device certification key | `refmd.v1.recovery-key` |
| `home_server` | current device certification key | `refmd.v1.home-server` |

The current device certification key is the one named by the latest preceding
authority record.

- In the state after a record, the valid certificate of a device is its latest
  certificate in that state, provided the device is not revoked in that state.
- A `device_revocation` of a full device is valid only if an authority record
  follows the device's latest certificate and precedes the revocation. A
  restricted device is revoked without a new authority record.
- An account's encryption key is usable for deliveries only while its latest
  account encryption key record follows its latest revocation of a full device.

### 5.1 Device enrollment

```
struct {
    Id account;
    Id device;
    SignaturePublicKey signing_key;
    KemPublicKey encryption_key;
    Hash nonce_commitment;    /* Hash(refmd.v1.enrollment-commitment, EnrollmentNonce) */
    Timestamp created;
    opaque description<0..255>; /* the device as the new device describes it */
} EnrollmentRequest;          /* sent by the new device */

struct {
    opaque nonce[32];
    Id account;
    Id device;
} EnrollmentNonce;            /* the new device's nonce */

struct {
    Id account;
    uint32 encryption_generation;
    Hash request;             /* Hash(refmd.v1.enrollment-request, EnrollmentRequest) */
} EnrollmentNonceContext;

struct {
    Id account;
    Hash request;
    uint32 encryption_generation;
    opaque nonce[32];         /* Derive(account encryption seed,
                                 refmd.v1.enrollment-nonce,
                                 EnrollmentNonceContext, 32) */
    Hash existing_certificate;
} EnrollmentResponseContent;

Signed EnrollmentResponseContent EnrollmentResponse;
                              /* label refmd.v1.enrollment-response, signed
                                 by a full device of the account */

struct {
    Id account;
    Hash request;
    opaque existing_nonce[32]; /* the nonce of a response */
    opaque nonce[32];         /* the new device's nonce */
} EnrollmentRevealContent;

Signed EnrollmentRevealContent EnrollmentReveal;
                              /* label refmd.v1.enrollment-reveal, signed
                                 with the request's signing_key */

struct {
    Id account;
    Hash request;
    Hash existing_certificate;
} EnrollmentDeclineContent;

Signed EnrollmentDeclineContent EnrollmentDecline;
                              /* label refmd.v1.enrollment-decline, signed
                                 by the existing device */

struct {
    EnrollmentRequest request;
    opaque existing_nonce[32];
    opaque nonce[32];         /* the new device's nonce */
} EnrollmentTranscript;
```

The account encryption seed of the response's generation is the 64-byte
seed of the account encryption key pair. Every full device holds it, so every
full device derives the same `existing_nonce` for a request and the
transcript does not depend on which device answered.

The devices compare seven emoji. They are the first 42 bits of
*Hash(`refmd.v1.enrollment-code`, `EnrollmentTranscript`)*, read as seven
6-bit values from the most significant bit, each an index into this list:

| | | | | | | | |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 0 dog | 1 cat | 2 lion | 3 horse | 4 unicorn | 5 pig | 6 elephant | 7 rabbit |
| 8 panda | 9 rooster | 10 penguin | 11 turtle | 12 fish | 13 octopus | 14 butterfly | 15 flower |
| 16 tree | 17 cactus | 18 mushroom | 19 globe | 20 moon | 21 cloud | 22 fire | 23 banana |
| 24 apple | 25 strawberry | 26 corn | 27 pizza | 28 cake | 29 heart | 30 smiley | 31 robot |
| 32 hat | 33 glasses | 34 spanner | 35 santa | 36 thumbs up | 37 umbrella | 38 hourglass | 39 clock |
| 40 gift | 41 light bulb | 42 book | 43 pencil | 44 paperclip | 45 scissors | 46 lock | 47 key |
| 48 hammer | 49 telephone | 50 flag | 51 train | 52 bicycle | 53 aeroplane | 54 rocket | 55 trophy |
| 56 ball | 57 guitar | 58 trumpet | 59 bell | 60 anchor | 61 headphones | 62 folder | 63 pin |

### 5.2 Account secrets

```
struct {
    uint32 authority_generation;
    opaque certification_seed[32];
    uint32 encryption_generation;
    opaque encryption_seed[64];
} AccountSecrets;

struct {
    Id account;
    Id device;
    uint32 authority_generation;
    uint32 encryption_generation;
} AccountSecretsContext;
```

Account secrets are transferred as *Seal(device encryption key,
`refmd.v1.account-secrets`, `AccountSecretsContext`, `AccountSecrets`)*. The
receiving device accepts them only if the public keys generated from the seeds
equal the current device certification key and account encryption key in its
verified account log, and the generations equal theirs, because HPKE base mode
does not authenticate the sender.

### 5.3 Recovery

```
struct {
    opaque identity_seed[32];
    AccountSecrets secrets;
} RecoveryBackupContent;

struct {
    Id account;
    uint32 recovery_generation;
    uint64 backup_sequence;
} RecoveryBackupContext;

struct {
    RecoveryBackupContext context;
    HpkeCiphertext ciphertext;
} RecoveryBackup;
```

`ciphertext` is *Seal(recovery encapsulation key, `refmd.v1.recovery-backup`,
`context`, `RecoveryBackupContent`)*. `backup_sequence` increases with each
replacement. A backup is not signed, because anyone can encrypt to the recovery
encapsulation key. A client accepts a decrypted backup only if the public keys
generated from its seeds equal the current identity, certification, and account
encryption keys in the account log.

**Recovery key text.** The 32-byte recovery key, followed by four zero bits, is
encoded as 52 characters of Crockford Base32. Four more characters encode the
first 20 bits of *Hash(`refmd.v1.recovery-key-check`, `RecoveryKey`)*, where
`struct { opaque key[32]; } RecoveryKey`. The 56 characters are shown in
fourteen groups of four separated by hyphens. A decoder ignores hyphens and
spaces, accepts lower case, reads `I` and `L` as `1` and `O` as `0`, and
rejects a text with a different length, nonzero padding bits, or a wrong check.

### 5.4 Identity verification code

For each of the two accounts, *F* = *Hash(`refmd.v1.safety-number`,
`SafetyNumberInput`)*, where `struct { Id account; SignaturePublicKey
identity_key; } SafetyNumberInput`. The first 30 bytes of *F* are split into six
5-byte big-endian integers, and each is written as five decimal digits of its
value modulo 100,000. The 30-digit strings of the two accounts are concatenated,
the one with the smaller *F* first, giving sixty digits shown in twelve groups
of five.

### 5.5 Account preferences

```
struct {
    opaque key<1..255>;                  /* UTF-8 setting name */
    Timestamp updated;                   /* Unix milliseconds, for LWW merge */
    optional<opaque<0..3145728>> value;  /* UTF-8 setting value (<= 3 MiB), or absent */
} PreferenceEntry;

struct {
    PreferenceEntry entries<0..4194304>; /* 4-byte length prefix; total <= 4 MiB */
} PreferencesPayload;

struct {
    Id account;
    Hash signer_certificate;
    uint64 authority_generation;
    AeadCiphertext ciphertext;        /* Encrypt(account preferences key,
                                         refmd.v1.account-preferences,
                                         PreferencesContext, PreferencesPayload) */
} AccountPreferencesBody;

Signed AccountPreferencesBody AccountPreferences;
                                      /* label refmd.v1.account-preferences,
                                         signed by a full device of the account */
```

The account preferences key is derived from the device certification key seed
for `PreferencesContext { account, authority_generation }`. `ciphertext`'s
`sender_certificate` equals `signer_certificate`.

## 6. Workspace Authorization Log

### 6.1 Entries

```
enum {
    create_workspace(1), add_member(2), change_member_role(3),
    remove_member(4), define_role(5), change_role(6), delete_role(7),
    create_share_link(8), change_share_link(9), revoke_share_link(10),
    replace_workspace_key(11), set_audit_key(12), change_settings(13),
    delete_workspace(14)
} OperationType;

struct {
    uint16 version = 1;
    Id workspace;
    uint64 sequence;                    /* 0 for create_workspace */
    Hash previous;                      /* zero for create_workspace */
    Timestamp created;
    Id author_account;
    Hash author_certificate;
    uint64 author_account_sequence;     /* latest record of the author's
                                           account log verified by the author */
    OperationType type;
    select (type) {
        case create_workspace:      CreateWorkspace;
        case add_member:            AddMember;
        case change_member_role:    ChangeMemberRole;
        case remove_member:         RemoveMember;
        case define_role:           RoleDefinition;
        case change_role:           RoleDefinition;
        case delete_role:           DeleteRole;
        case create_share_link:     CreateShareLink;
        case change_share_link:     ChangeShareLink;
        case revoke_share_link:     RevokeShareLink;
        case replace_workspace_key: ReplaceWorkspaceKey;
        case set_audit_key:         SetAuditKey;
        case change_settings:       WorkspaceSettings;
        case delete_workspace:      struct {};
    } operation;
} AuthorizationEntryContent;

Signed AuthorizationEntryContent AuthorizationEntry;
```

An entry is signed by the author's device signing key with label
`refmd.v1.authorization-entry`. `previous` is the authorization entry hash of
the preceding entry. `author_certificate` must be certified, and its device not
revoked, in the state of the author's account log after the record with
sequence number `author_account_sequence`. Along the log, the
`author_account_sequence` of each author account never decreases.

```
struct {
    uint64 epoch;
    AeadCiphertext ciphertext;
} EncryptedMetadata;      /* Encrypt(workspace metadata key of epoch,
                             refmd.v1.workspace-metadata, WorkspaceEpoch, ...) */

struct {
    Id role;
    uint16 permissions;
    EncryptedMetadata name;             /* plaintext: UTF-8, 1 to 1,024 bytes */
} RoleDefinition;

struct {
    uint32 trash_retention_days;
    uint32 history_retention_days;
    EncryptedMetadata private_settings; /* plaintext: PrivateSettings */
} WorkspaceSettings;

struct {
    opaque id<1..255>;                  /* the plugin's manifest identifier */
    opaque url<1..2^16-1>;              /* an HTTPS URL of its module */
    Hash module;                        /* SHA-384 of the module */
} RecommendedPlugin;

struct {
    opaque name<1..2^16-1>;
    RecommendedPlugin recommended_plugins<0..2^16-1>;
} PrivateSettings;

struct {
    Hash owner_fingerprint;
    RoleDefinition roles<0..2^16-1>;
    WorkspaceSettings settings;
    Hash key_check;                     /* workspace key check of epoch 0 */
} CreateWorkspace;

struct {
    Id account;
    Hash identity_fingerprint;
    Id role;
    optional<EncryptedMetadata> address;  /* label refmd.v1.member-address,
                                             context MemberNameContext */
} AddMember;
struct { Id account; Id role; } ChangeMemberRole;
struct { Id account; } RemoveMember;
struct { Id role; } DeleteRole;

enum { view(1), comment(2), edit(3) } ShareLevel;

struct {
    Id link;
    Id resource;
    ShareLevel level;
    optional<Timestamp> expires;
    optional<uint32> guest_limit;
    SignaturePublicKey grant_key;
    Hash access_token;                  /* access token hash */
    optional<EncryptedMetadata> invitee_name;  /* guest invitations only */
} CreateShareLink;

struct {
    Id link;
    optional<Timestamp> expires;
    optional<uint32> guest_limit;
} ChangeShareLink;

struct { Id link; } RevokeShareLink;

enum { member_removed(1), device_revoked(2), manual(3) } KeyReplacementReason;

struct {
    uint64 epoch;
    KeyReplacementReason reason;
    Hash key_check;                     /* workspace key check of epoch */
    AeadCiphertext previous_key;        /* section 7.1 */
} ReplaceWorkspaceKey;

struct { uint32 generation; KemPublicKey key; } SetAuditKey;
```

A role identifier of 16 zero bytes designates the owner role.

### 6.2 Permission sets

A `uint16` permission set has one bit per permission. Bit 0 is the least
significant bit.

| Bit | Permission | Bit | Permission |
| --- | --- | --- | --- |
| 0 | `edit` | 8 | `view_audit` |
| 1 | `delete` | 9 | `manage_members` |
| 2 | `purge` | 10 | `manage_roles` |
| 3 | `comment` | 11 | `manage_workspace` |
| 4 | `manage_comments` | 12 | `automation` |
| 5 | `share` | 13 | `personal_plugins` |
| 6 | `manage_sharing` | 14 | `export` |
| 7 | `publish` | | |

Bit 15 is reserved and must be zero (`0x7fff` maximum defined mask).

## 7. Key Distribution

### 7.1 Workspace keys

```
struct {
    Id workspace;
    uint64 epoch;
    Id recipient_account;
    uint32 encryption_generation;
} WorkspaceKeyContext;

struct {
    WorkspaceKeyContext context;
    Signer signer;
    HpkeCiphertext sealed;              /* plaintext: the 32-byte key */
} WorkspaceKeyDeliveryContent;

Signed WorkspaceKeyDeliveryContent WorkspaceKeyDelivery;
```

`sealed` is *Seal(recipient's account encryption key,
`refmd.v1.workspace-key`, `context`, key)*. The delivery is signed by the
sender's device signing key with label `refmd.v1.workspace-key`. The recipient
accepts the key only if its workspace key check equals the `key_check` recorded
for the epoch.

In `ReplaceWorkspaceKey`, `previous_key` is *Encrypt(new workspace key,
`refmd.v1.key-chain`, `WorkspaceEpoch` of the new epoch, previous key)*.

### 7.2 Resource keys

```
struct {
    Id resource;
    uint64 version;
    Hash key_check;                     /* resource key check of version */
    AeadCiphertext wrapped;
    optional<AeadCiphertext> previous;
} ResourceKeyItem;

struct {
    Id workspace;
    uint64 epoch;
    Signer signer;
    uint32 item_count;
    Hash items;                         /* Merkle tree hash of the items */
} ResourceKeyBatchContent;

Signed ResourceKeyBatchContent ResourceKeyBatch;

struct {
    ResourceKeyBatch batch;
    ResourceKeyItem items<1..2^32-1>;
} ResourceKeys;

struct {
    ResourceKeyBatch batch;
    uint32 index;
    ResourceKeyItem item;
    Hash path<0..2^16-1>;               /* inclusion proof of item */
} ResourceKeyExcerpt;
```

- `wrapped` is *Encrypt(workspace key of `epoch`, `refmd.v1.resource-key`,
  `ResourceVersion`, resource key)*.
- `previous`, present for every version after the first, is *Encrypt(resource
  key of `version`, `refmd.v1.key-chain`, `ResourceVersion`, previous resource
  key)*.
- The batch is signed with label `refmd.v1.resource-key`. `epoch` is the
  current epoch in the referenced authorization state. A batch names each
  resource at most once.
- `items` is the Merkle tree hash of RFC 9162, section 2.1.1, over the items in
  order, where the hash of a leaf is *Hash(`refmd.v1.resource-key-leaf`,
  `ResourceKeyItem`)* and the hash of an interior node is
  *Hash(`refmd.v1.resource-key-node`, `MerkleNode`)*, with `struct { Hash
  left; Hash right; } MerkleNode`. `item_count` is the number of items.
- `ResourceKeys` carries a batch with all its items. `ResourceKeyExcerpt`
  carries one item with its inclusion proof, as in RFC 9162, section 2.1.3, for
  recipients that receive only some items, such as guests.

### 7.3 Share links and guests

```
struct {
    Id resource;
    uint64 version;
    AeadCiphertext wrapped;   /* Encrypt(link wrapping key, refmd.v1.link-key,
                                 ResourceVersion, resource key) */
} LinkKeyItem;

struct {
    Id workspace;
    Id link;
    Signer signer;
    LinkKeyItem items<1..2^32-1>;
} LinkKeysContent;

Signed LinkKeysContent LinkKeys;         /* label refmd.v1.link-key */

struct {
    Id workspace;
    Id link;
    Id guest;
    SignaturePublicKey signing_key;
    KemPublicKey encryption_key;
    ShareLevel level;
    optional<Timestamp> expires;
} GuestCertificateContent;

Signed GuestCertificateContent GuestCertificate;  /* label refmd.v1.guest-certificate,
                                                     signed by the link grant key */

struct {
    Id workspace;
    Id link;
    Hash guest_certificate;
    uint64 key_version;       /* of the shared resource */
    AeadCiphertext display_name;  /* Encrypt(metadata key of the shared resource,
                                     refmd.v1.guest-display-name,
                                     ResourceVersion, UTF-8 name) */
} GuestProfileContent;

Signed GuestProfileContent GuestProfile;  /* label refmd.v1.guest-profile,
                                             signed by the guest */

struct {
    Id workspace;
    Id link;
    Hash guest_certificate;
    Timestamp created;
} GuestRenewalContent;

Signed GuestRenewalContent GuestRenewal;  /* label refmd.v1.guest-renewal,
                                             signed by the guest */

struct {
    Id workspace;
    Id link;
    Hash guest_certificate;
} GuestKeyContext;

struct { Id resource; uint64 version; opaque key[32]; } GuestKeyItem;

struct { GuestKeyItem items<1..2^32-1>; } GuestKeys;

struct {
    GuestKeyContext context;
    Signer signer;
    HpkeCiphertext sealed;    /* Seal(guest encryption key, refmd.v1.guest-key,
                                 context, GuestKeys) */
} GuestKeyDeliveryContent;

Signed GuestKeyDeliveryContent GuestKeyDelivery;  /* label refmd.v1.guest-key */
```

- `LinkKeys` and `GuestKeyDelivery` are signed by the device of a member. A
  `LinkKeys` structure names each resource version at most once. A key they
  carry is accepted only if its resource key check equals the `key_check` of
  the resource key item of that version.
- A guest may publish a display name in a `GuestProfile`. The name of the
  guest of a guest invitation is set by the inviting member in
  `invitee_name`.
- `level` equals the link's level. When the link has an expiry, `expires` MUST
  be present and satisfy `guest.expires <= link.expires` (`matches_link`).

A share link is the URL `https://{host}/s/{workspace}/{link}#{secret}`, where
the identifiers and the 32-byte secret are encoded as base64url without
padding. When protected with a password, the fragment is
`#p.{wrapped}`, where `wrapped` is the base64url encoding (without padding) of
`salt[16] ‖ nonce[12] ‖ ciphertext[48]`: the 32-byte secret encrypted with
AES-256-GCM under the 32-byte key from PBKDF2-HMAC-SHA256 (600,000 iterations,
`salt`) using associated data `"refmd:share-link-password:v1" ‖ workspace[16] ‖
link[16]`. A development server on the loopback interface, such as
`localhost:4000`, uses `http://`; clients accept plain HTTP for no other host.

### 7.4 Restricted devices and audit keys

```
enum { workspace_key(1), resource_key(2) } KeyItemType;

struct {
    KeyItemType type;
    Id id;                    /* workspace or resource */
    uint64 version;           /* epoch or version */
    opaque key[32];
} KeyItem;

struct { KeyItem items<0..2^32-1>; } ScopedKeys;

struct { Id account; Id device; Hash device_certificate; } ScopedKeysContext;

struct {
    Id workspace;
    uint32 audit_generation;
    Id recipient_account;
    uint32 encryption_generation;
} AuditKeyContext;

struct {
    ScopedKeysContext context;
    Hash sender_certificate;
    uint64 sender_account_sequence;
    HpkeCiphertext sealed;    /* Seal(device encryption key, refmd.v1.scoped-keys,
                                 context, ScopedKeys) */
} ScopedKeysDeliveryContent;

Signed ScopedKeysDeliveryContent ScopedKeysDelivery;  /* label refmd.v1.scoped-keys,
                                                         signed by a full device
                                                         of the same account */

struct {
    AuditKeyContext context;
    Signer signer;
    HpkeCiphertext sealed;    /* Seal(account encryption key, refmd.v1.audit-key,
                                 context, 64-byte audit key pair seed) */
} AuditKeyDeliveryContent;

Signed AuditKeyDeliveryContent AuditKeyDelivery;  /* label refmd.v1.audit-key,
                                                     signed by a member holding
                                                     view_audit */
```

Each key in `ScopedKeys` is accepted only if its workspace or resource key
check equals the recorded `key_check`, and a delivered audit seed only if it
generates the encapsulation key recorded for its generation.

## 8. Content

### 8.1 Content header

```
struct {
    Id workspace;
    Id resource;
    uint64 key_version;
    Signer signer;
    uint64 sequence;          /* per sender and resource, starting at 0, shared by
                                 all structures with a content header */
} ContentHeader;
```


### 8.2 Update batches and snapshots

```
struct {
    ContentHeader header;
    AeadCiphertext ciphertext;   /* Encrypt(content key, refmd.v1.update-batch,
                                    header, collaborative update) */
} UpdateBatchContent;

Signed UpdateBatchContent UpdateBatch;   /* label refmd.v1.update-batch */

struct {
    Hash sender_certificate;
    uint64 last_sequence;
} Coverage;               /* sender_certificate: a signer certificate hash */

struct {
    ContentHeader header;
    Coverage covers<0..2^32-1>;          /* sorted by sender_certificate */
    AeadCiphertext ciphertext;   /* Encrypt(content key, refmd.v1.snapshot,
                                    header, document state) */
} SnapshotContent;

Signed SnapshotContent Snapshot;         /* label refmd.v1.snapshot */
```

A resource's metadata, such as its title, type, parent, tags, and trash state,
is part of its collaborative state, so it is encrypted, signed, and merged like
its content. A folder is a resource whose collaborative state holds only
metadata.

### 8.3 Attachments

```
struct {
    ContentHeader header;
    Id attachment;
    uint32 chunk_count;       /* must be >= 1 (0-byte attachments emit 1 empty chunk) */
    Hash chunks;              /* Hash(refmd.v1.attachment-chunks, AttachmentChunks) */
} AttachmentManifestContent;

Signed AttachmentManifestContent AttachmentManifest;  /* label refmd.v1.attachment */

struct {
    Id workspace;
    Id resource;
    Id attachment;
    uint64 key_version;
    uint32 index;
    uint8 final;              /* 1 for the last chunk, otherwise 0 */
} ChunkContext;

struct { AeadCiphertext chunks<0..2^32-1>; } AttachmentChunks;
```

An attachment is split into chunks of at most 1 MiB. Each chunk is
*Encrypt(attachment key, `refmd.v1.attachment-chunk`, `ChunkContext`, chunk)*.

### 8.4 Comment events

```
enum { post(1), edit(2), delete(3), resolve(4), reopen(5) } CommentEventType;

struct {
    ContentHeader header;
    CommentEventType type;
    Id comment;               /* the new comment, or the comment acted on */
    AeadCiphertext body;      /* Encrypt(comment key, refmd.v1.comment-event,
                                 header, CommentBody) */
} CommentEventContent;

Signed CommentEventContent CommentEvent;  /* label refmd.v1.comment-event */

struct {
    Id thread;                /* equal to comment when starting a thread */
    opaque start<0..2^16-1>;  /* where the commented text starts */
    opaque end<0..2^16-1>;    /* where it ends */
    Timestamp created;        /* when the author wrote it */
    opaque text<0..2^20-1>;
} CommentBody;
```

`CommentBody` is used for `post` and `edit`. For the other types the plaintext
is empty. `start` and `end` are stable positions in the collaborative document
(Loro cursors) of the first character the thread comments on and of the place
after its last, so that text typed at either edge stays outside. They are
empty in a reply, in an edit, and in a thread on the whole document. `created`
is the author's clock, as claimed by the author, and serves only to show when a
comment was written or edited.

### 8.5 Presence

```
struct {
    Id workspace;
    Id resource;
    uint64 key_version;
} PresenceContext;

struct {
    PresenceContext context;
    AeadCiphertext ciphertext; /* Encrypt(presence key, refmd.v1.presence,
                                  context, presence state) */
} PresenceMessage;
```

Presence messages are not signed.

The presence state is:

```
struct {
    uint64 sent;                 /* milliseconds since the Unix epoch */
    opaque anchor<0..2^16-1>;    /* stable position where the selection starts */
    opaque head<0..2^16-1>;      /* stable position of the caret */
    opaque name<0..128>;         /* the name the sender calls itself: a
                                    member's published name or a guest's
                                    display name; may be empty */
} PresenceState;
```

`anchor` and `head` are stable positions in the collaborative document's body
text, which follow the text around them through concurrent edits; they are
equal when nothing is selected. A client sends its state when its caret or
selection changes, at most 10 times per second, and again every 10 seconds
while the document stays open; it stops showing another device's state that
has not been repeated for 30 seconds.

### 8.6 Audit entries

```
enum {
    create(1), trash(2), restore(3), purge(4), publish(5), withdraw(6),
    restore_version(7), move(8), rename(9)
} AuditOperation;

struct {
    AuditOperation operation;
    Id resource;
    Timestamp time;
} AuditRecord;

struct {
    Id workspace;
    uint32 audit_generation;
    Signer signer;
} AuditContext;

struct {
    AuditContext context;
    HpkeCiphertext sealed;    /* Seal(audit encapsulation key, refmd.v1.audit-entry,
                                 context, AuditRecord) */
} AuditEntryContent;

Signed AuditEntryContent AuditEntry;      /* label refmd.v1.audit-entry */
```

### 8.7 Notifications

```
enum { mention(1), reply(2), share(3) } NotificationType;

struct {
    NotificationType type;
    Id workspace;
    Id resource;
    optional<Id> comment;
    opaque excerpt<0..1024>;
    Timestamp created;        /* when the sender created it */
} NotificationBody;

struct {
    Id workspace;
    Id recipient_account;
    uint32 encryption_generation;
    Signer signer;
} NotificationContext;

struct {
    NotificationContext context;
    HpkeCiphertext sealed;    /* Seal(account encryption key, refmd.v1.notification,
                                 context, NotificationBody) */
} NotificationContent;

Signed NotificationContent Notification;  /* label refmd.v1.notification */
```

A client shows a notification once, identified by the SHA-384 hash of its
`NotificationContent`, and with the time in `created`, which the signature
covers through the ciphertext. It discards a notification whose `created` is
more than five minutes after the time the server stored it, since a sender's
clock may differ from the server's by that much but a later time cannot be
genuine. A time before the workspace's creation, less those five minutes, or
more than 30 days before the server stored the notification, its retention,
is shown as that bound instead, so that a sender cannot bury a notification
among old ones.

### 8.8 Server requests

The operations that the server enforces (authorization, section 2) are
requested with a structure signed by a device, so that only a device valid in
the latest states, and not a login alone, can request them.

```
enum {
    trash(1), restore(2), purge(3), publish(4), withdraw(5)
} ServerOperation;

struct {
    Id workspace;
    Id resource;
    ServerOperation operation;
    Timestamp created;
    Hash content;             /* publish: SHA-384 of the Markdown text;
                                 otherwise zero */
    Signer signer;
} ServerRequestContent;

Signed ServerRequestContent ServerRequest;  /* label refmd.v1.server-request */
```

The server accepts a request if the signer is a device whose certificate is
valid in the referenced state and still valid in the latest verified state of
its account log; its account holds, in the latest authorization state, `delete`
for `trash` and `restore`, `purge` for `purge`, and `publish` for `publish` and
`withdraw`, intersected with the scope of a restricted device; `created` is
within five minutes of the server's clock; and no request with the same
`ServerRequestContent` has been accepted within the last ten minutes. The
server recognizes a request by the SHA-384 hash of its `ServerRequestContent`,
not of its signature.

### 8.9 Invitations

A member who may add members invites an address without an account with a
structure signed by a device (sync, section 11.3).

```
struct {
    Id workspace;
    opaque email<1..320>;     /* trimmed, in lowercase */
    Id role;
    Timestamp created;
    Signer signer;
} InvitationContent;

Signed InvitationContent Invitation;  /* label refmd.v1.invitation */
```

An invitation is accepted, by the server when it is handed over and by
clients when they act on it, if the signer is a device whose certificate is
valid in the referenced state and still valid in the latest verified state of
its account log; its account holds `manage_members` in the latest
authorization state, intersected with the scope of a restricted device, and
may give `role` there (authorization, section 4, rule 1); the workspace is not
deleted; `email` is the address the invitation is used for; and `created` is
no more than thirty days before the evaluator's clock and no more than five
minutes after it.

### 8.10 Member names

```
struct {
    WorkspaceEpoch epoch;
    Id account;               /* the member named */
} MemberNameContext;

struct {
    Id workspace;
    Signer signer;            /* a full device of the member */
    uint64 revision;          /* the highest revision of a member wins */
    EncryptedMetadata name;   /* Encrypt(workspace metadata key of name.epoch,
                                 refmd.v1.member-name, MemberNameContext,
                                 UTF-8 name of at most 128 bytes) */
} MemberProfileContent;

Signed MemberProfileContent MemberProfile;  /* label refmd.v1.member-profile */
```

The `address` of an `AddMember` operation is encrypted the same way with the
label `refmd.v1.member-address`, for the epoch current in the state the entry
refers to and the added account. Both open only for holders of the workspace
key; members of later epochs open them through the chain of epochs.

## 9. Signers

Unless stated otherwise, a structure is signed by the signing key of the device
or guest whose certificate hash appears in it as `signer.certificate`,
`sender_certificate`, or `author_certificate`, and the `sender_certificate` of
every `AeadCiphertext` inside a signed structure equals that certificate hash.
Whether a signed structure is accepted is specified in
[Authorization](../security/authorization.md), section 7.

## 10. Labels

Every label is used in exactly one role: as a signature context, a derivation,
an HPKE `info`, AEAD associated data, or a hash. A label may serve two roles
only where this table says so.

| Label | Use |
| --- | --- |
| `refmd.v1.authority-record` | Signature |
| `refmd.v1.device-certificate` | Signature |
| `refmd.v1.device-revocation` | Signature |
| `refmd.v1.account-encryption-key` | Signature |
| `refmd.v1.recovery-key` | Signature |
| `refmd.v1.authorization-entry` | Signature |
| `refmd.v1.guest-certificate` | Signature |
| `refmd.v1.guest-profile` | Signature |
| `refmd.v1.guest-renewal` | Signature |
| `refmd.v1.update-batch` | Signature and AEAD |
| `refmd.v1.snapshot` | Signature and AEAD |
| `refmd.v1.comment-event` | Signature and AEAD |
| `refmd.v1.attachment` | Signature |
| `refmd.v1.resource-key` | Signature and AEAD |
| `refmd.v1.link-key` | Signature and AEAD |
| `refmd.v1.workspace-key` | Signature and HPKE |
| `refmd.v1.guest-key` | Signature and HPKE |
| `refmd.v1.scoped-keys` | Signature and HPKE |
| `refmd.v1.audit-key` | Signature and HPKE |
| `refmd.v1.audit-entry` | Signature and HPKE |
| `refmd.v1.notification` | Signature and HPKE |
| `refmd.v1.server-request` | Signature |
| `refmd.v1.enrollment-response` | Signature |
| `refmd.v1.enrollment-reveal` | Signature |
| `refmd.v1.enrollment-decline` | Signature |
| `refmd.v1.account-preferences` | Signature and AEAD |
| `refmd.v1.account-preferences-key` | Derivation |
| `refmd.v1.member-profile` | Signature |
| `refmd.v1.member-address` | AEAD |
| `refmd.v1.member-name` | AEAD |
| `refmd.v1.invitation` | Signature |
| `refmd.v1.account-secrets` | HPKE |
| `refmd.v1.recovery-backup` | HPKE |
| `refmd.v1.key-chain` | AEAD |
| `refmd.v1.workspace-metadata` | AEAD |
| `refmd.v1.attachment-chunk` | AEAD |
| `refmd.v1.presence` | AEAD |
| `refmd.v1.guest-display-name` | AEAD |
| `refmd.v1.sender-key` | Derivation |
| `refmd.v1.workspace-metadata-key` | Derivation |
| `refmd.v1.content-key` | Derivation |
| `refmd.v1.metadata-key` | Derivation |
| `refmd.v1.attachment-key` | Derivation |
| `refmd.v1.comment-key` | Derivation |
| `refmd.v1.presence-key` | Derivation |
| `refmd.v1.recovery-seed` | Derivation |
| `refmd.v1.link-wrapping-key` | Derivation |
| `refmd.v1.link-grant-key` | Derivation |
| `refmd.v1.link-access-token` | Derivation |
| `refmd.v1.enrollment-nonce` | Derivation |
| `refmd.v1.account-fingerprint` | Hash |
| `refmd.v1.account-record-hash` | Hash |
| `refmd.v1.authorization-entry-hash` | Hash |
| `refmd.v1.guest-certificate-hash` | Hash |
| `refmd.v1.link-access-token-hash` | Hash |
| `refmd.v1.crdt-peer` | Hash |
| `refmd.v1.enrollment-request` | Hash |
| `refmd.v1.enrollment-commitment` | Hash |
| `refmd.v1.enrollment-code` | Hash |
| `refmd.v1.recovery-key-check` | Hash |
| `refmd.v1.safety-number` | Hash |
| `refmd.v1.attachment-chunks` | Hash |
| `refmd.v1.workspace-key-check` | Hash |
| `refmd.v1.resource-key-check` | Hash |
| `refmd.v1.resource-key-leaf` | Hash |
| `refmd.v1.resource-key-node` | Hash |
| `refmd.v1.home-server` | Signature |
| `refmd.v1.s2s-request` | Signature |
| `refmd.v1.server-keys` | Signature |
| `refmd.v1.s2s-body-hash` | Hash |
| `refmd.v2.authorization-entry` | Signature |
| `refmd.v2.federated-invite` | Signature |
| `refmd.v2.invite-acceptance` | Signature |
| `refmd.v2.workspace-key` | Signature and HPKE |
| `refmd.v2.resource-key` | Signature and AEAD |
| `refmd.v2.link-key` | Signature and AEAD |
| `refmd.v2.guest-key` | Signature and HPKE |
| `refmd.v2.guest-profile` | Signature |
| `refmd.v2.scoped-keys` | Signature and HPKE |
| `refmd.v2.audit-key` | Signature and HPKE |
| `refmd.v2.audit-entry` | Signature and HPKE |
| `refmd.v2.update-batch` | Signature and AEAD |
| `refmd.v2.snapshot` | Signature and AEAD |
| `refmd.v2.comment-event` | Signature and AEAD |
| `refmd.v2.attachment` | Signature |
| `refmd.v2.notification` | Signature and HPKE |
| `refmd.v2.member-profile` | Signature |
| `refmd.v2.resource-trash` | Signature |
| `refmd.v2.resource-purge` | Signature |
| `refmd.v2.key-chain` | AEAD |
| `refmd.v2.resource-key-chain` | AEAD |
| `refmd.v2.workspace-metadata` | AEAD |
| `refmd.v2.member-address` | AEAD |
| `refmd.v2.member-name` | AEAD |
| `refmd.v2.attachment-chunk` | AEAD |
| `refmd.v2.presence` | AEAD |
| `refmd.v2.guest-display-name` | AEAD |
| `refmd.v2.invite-preview` | HPKE |
| `refmd.v2.sender-key` | Derivation |
| `refmd.v2.workspace-metadata-key` | Derivation |
| `refmd.v2.content-key` | Derivation |
| `refmd.v2.metadata-key` | Derivation |
| `refmd.v2.attachment-key` | Derivation |
| `refmd.v2.comment-key` | Derivation |
| `refmd.v2.presence-key` | Derivation |
| `refmd.v2.authorization-entry-hash` | Hash |
| `refmd.v2.workspace-key-id` | Hash |
| `refmd.v2.resource-key-id` | Hash |
| `refmd.v2.audit-key-id` | Hash |
| `refmd.v2.role-id` | Hash |
| `refmd.v2.federated-invite-hash` | Hash |
| `refmd.v2.resource-key-leaf` | Hash |
| `refmd.v2.resource-key-node` | Hash |
| `refmd.v2.frontier-hash` | Hash |
| `refmd.v2.attachment-chunks` | Hash |

## 10.1 V2 Content-Addressed Key DAG and S2S Structures

Sections 6–8 above define the legacy v1 linear-log wire structures (still
decoded for read-only migration of legacy workspaces). All newly created
workspaces use the **v2 federated content-addressed key DAG**
(`crates/protocol/src/federation/`), whose object types (`10` and `32..48` in
[Synchronization](../sync-protocol.md), section 3.1) and labels (`refmd.v2.*` and
`refmd.v1.s2s-*`/`server-keys` above) differ from v1 as follows:

- **DAG authorization (`AuthorizationEntryContentV2`, `version = 2`):**
  Replaces linear `sequence`/`previous` with `parents` (0 for root, 1..=16
  canonical ascending entry hashes) and `auth_parents` (0..=16). Operations
  extend v1 (`1..14`) with `AcceptInvite(15)` (carrying `FederatedInvite` with
  optional `refmd.v2.invite-preview` HPKE preview and signed
  `InviteAcceptance`). `RoleDefinitionV2` includes a 16-byte `salt` hashed via
  `refmd.v2.role-id`; `AddMemberV2` carries an optional `home_server`;
  `ReplaceWorkspaceKeyV2` uses `key_parents` (1..=16), `covered_accounts`,
  `previous_keys` (`ChainedKey` wrapped under `refmd.v2.key-chain`), and
  `KeyReplacementReasonV2::ProtocolUpgrade(4)`.
- **Content-addressed keys & deliveries (`33..39`, `10`):** Replaces numeric
  `epoch`/`version`/`audit_generation` with SHA-384 key IDs (`workspace_key_id`,
  `resource_key_id`, `audit_key_id`). `AuthorizationRefV2` carries 1..=16
  sorted DAG head hashes (`frontier_hash`); `ResourceKeysV2` chains prior
  resource keys under `refmd.v2.resource-key-chain`; `LinkKeysV2` binds
  `link: Id` in `LinkKeyWrapContextV2` AAD; `ScopedKeysDeliveryV2` (`10`)
  carries explicit `workspace`, optional `resource`, and `key_id` per item.
- **V2 content, presence, and persistent trash/purge (`40..48`):**
  `ContentHeaderV2` references `SignerV2` and `resource_key_id` for
  `UpdateBatchV2`, `SnapshotV2`, `AttachmentManifestV2`, `CommentEventV2`,
  `PresenceMessageV2`, `AuditEntryV2`, `NotificationV2`, and
  `MemberProfileV2`. `ResourceTrashEvent` (47) and `ResourcePurgeTombstone`
  (48) persist trash and purge state across federated servers. V2 workspaces
  continue using `ServerRequest` and `Invitation` (setting `sequence = 0` and
  `entry = first DAG head` in `Signer.authorization`, evaluated against the
  resolved DAG state).
- **Server-to-server HTTP authentication (`federation/s2s.rs`):**
  `ServerKeyDocument` (`refmd.v1.server-keys`, max 7-day validity, optional
  `KeyRotationAttestation`) and `S2sRequestToSign` (`refmd.v1.s2s-request`,
  `refmd.v1.s2s-body-hash`) authenticate peer servers via `Refmd-S2S` headers.

## 11. Rationale

**Fixed binary encoding.** Each structure has a single encoding determined by
its fields, so no canonicalization step is needed before signing or hashing,
and decoders are small. MLS (RFC 9420) uses the same approach. COSE (RFC 9052)
was not used: it defines no post-quantum HPKE suite for key delivery, its
ML-DSA profile (RFC 9964) forbids FIPS 204 context strings, and its flexibility
would require additional restrictions.

**Labels in every input.** Every signature, derivation, encryption, and hash
binds a label naming its purpose, so a value produced for one purpose is never
accepted for another.

**Signed key deliveries.** HPKE base mode does not authenticate the sender.
Signing each delivery with the sender's device key prevents the server from
delivering keys of its own choosing.

**Signer references in every signed structure.** Each signed structure records
the account log state and the authorization state its signer had verified.
Whether it is accepted therefore depends only on the structure and the logs,
not on when or in which order a client receives it, so every client reaches
the same decision.

**Key checks.** A delivered key cannot be authenticated by the delivery
signature alone, because a former member can still sign deliveries. Comparing
the key with a hash recorded by an authorized principal rejects keys of the
sender's own choosing. The check reveals nothing about a 256-bit random key.

**Batched key records.** An ML-DSA-87 signature is 4,627 bytes and takes about
a millisecond to produce. Replacing the keys of 10,000 resources with one
signature each would take seconds and tens of megabytes, so the keys replaced
together are signed once. The Merkle tree lets a guest verify the items of the
resources it can access without receiving the others.
