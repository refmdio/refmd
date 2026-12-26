use proptest::prelude::*;
use refmd_web_api::{
    BusMessage, Call, IncomingBusMessage, PresenceSender, Reply, Request, Start, Status,
    TabMessage, WorkerMessage, decode_wire,
};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn web_api_rpc_json_deserializers_never_panic(
        bytes in proptest::collection::vec(any::<u8>(), 0..512),
    ) {
        let _ = serde_json::from_slice::<Request>(&bytes);
        let _ = serde_json::from_slice::<Call>(&bytes);
        let _ = serde_json::from_slice::<WorkerMessage>(&bytes);
        let _ = serde_json::from_slice::<Reply>(&bytes);
        let _ = serde_json::from_slice::<PresenceSender>(&bytes);
        let _ = serde_json::from_slice::<BusMessage>(&bytes);
        let _ = serde_json::from_slice::<IncomingBusMessage>(&bytes);
        let _ = serde_json::from_slice::<TabMessage>(&bytes);
        let _ = serde_json::from_slice::<Start>(&bytes);
        let _ = serde_json::from_slice::<Status>(&bytes);
    }

    #[test]
    fn web_api_rpc_postcard_deserializers_never_panic(
        bytes in proptest::collection::vec(any::<u8>(), 0..512),
    ) {
        let _ = decode_wire::<Request>(&bytes);
        let _ = decode_wire::<Call>(&bytes);
        let _ = decode_wire::<WorkerMessage>(&bytes);
        let _ = decode_wire::<Reply>(&bytes);
        let _ = decode_wire::<PresenceSender>(&bytes);
        let _ = decode_wire::<BusMessage>(&bytes);
        let _ = decode_wire::<IncomingBusMessage>(&bytes);
        let _ = decode_wire::<TabMessage>(&bytes);
        let _ = decode_wire::<Start>(&bytes);
        let _ = decode_wire::<Status>(&bytes);
    }

    #[test]
    fn web_api_rpc_structured_json_never_panics(
        tag in "[a-z_]{1,24}",
        id in any::<u32>(),
        field in ".{0,64}",
    ) {
        let req = serde_json::json!({
            "id": id,
            "call": { "method": tag, "workspace": field }
        });
        let req_bytes = serde_json::to_vec(&req).unwrap();
        let _ = serde_json::from_slice::<Request>(&req_bytes);

        let msg = serde_json::json!({
            "kind": tag,
            "id": id,
            "message": field,
        });
        let msg_bytes = serde_json::to_vec(&msg).unwrap();
        let _ = serde_json::from_slice::<WorkerMessage>(&msg_bytes);
    }
}
