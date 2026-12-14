//! CF2a-2 : prouve zéro allocation tas lors du rejet d'un préfixe NALU invalide en dernière position.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::Cursor;

use utsushi_ipc::ErrorCode;
use utsushi_ipc::packet::{
    MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, PacketError, PacketKind, PacketState,
    read_packet_message_validated, read_packet_message_with_scratch,
};

struct CountingAlloc;

thread_local! {
    static TRACK: Cell<bool> = const { Cell::new(false) };
    static THREAD_ALLOCS: Cell<usize> = const { Cell::new(0) };
}

// SAFETY : délègue intégralement à `System` en comptant les allocations du thread courant lorsque `TRACK` est actif.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = TRACK.try_with(|t| {
            if t.get() {
                let _ = THREAD_ALLOCS.try_with(|c| c.set(c.get() + 1));
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn count_allocs<T>(f: impl FnOnce() -> T) -> (T, usize) {
    THREAD_ALLOCS.with(|c| c.set(0));
    TRACK.with(|t| t.set(true));
    let out = f();
    TRACK.with(|t| t.set(false));
    let n = THREAD_ALLOCS.with(Cell::get);
    (out, n)
}

fn build_video_packet_wire(payload: &[u8]) -> Vec<u8> {
    let frame_len = (1 + 25 + payload.len()) as u32;
    let mut wire = Vec::with_capacity(4 + frame_len as usize);
    wire.extend_from_slice(&frame_len.to_le_bytes());
    wire.push(PacketKind::VideoPacket as u8);
    wire.extend_from_slice(&1u32.to_le_bytes()); // epoch
    wire.extend_from_slice(&1_000i64.to_le_bytes()); // pts_us
    wire.extend_from_slice(&1_000i64.to_le_bytes()); // dts_us
    wire.push(0x05); // keyframe | has_dts
    wire.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    wire.extend_from_slice(payload);
    wire
}

/// CF2a-2 : plusieurs NALU valides suivis d'un dernier NALU à préfixe invalide -> rejet `InvalidNalu`
/// avec zéro allocation tas avant validation complète de la structure.
#[test]
fn given_invalid_nalu_in_last_position_when_read_validated_then_zero_allocation() {
    let mut payload = Vec::new();
    for nalu in
        [&[0x67u8, 0x42, 0x00, 0x1e][..], &[0x68, 0xce, 0x3c, 0x80][..], &[0x65, 0x88, 0x84, 0x01, 0x02, 0x03][..]]
    {
        payload.extend_from_slice(&(nalu.len() as u32).to_be_bytes());
        payload.extend_from_slice(nalu);
    }
    // 4e NALU (dernière position) : annonce 200 octets alors qu'il ne reste que 4 octets
    payload.extend_from_slice(&200u32.to_be_bytes());
    payload.extend_from_slice(&[0x41, 0x9a, 0x00, 0x01]);

    let wire = build_video_packet_wire(&payload);
    let mut cursor = Cursor::new(wire.as_slice());

    let (res, allocs) = count_allocs(|| {
        read_packet_message_validated(&mut cursor, MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES, Some(4))
    });
    let err = res.unwrap_err();

    assert_eq!(err, PacketError::InvalidNalu);
    assert_eq!(err.to_error_code(), ErrorCode::CorruptMedia);
    assert_eq!(allocs, 0, "un préfixe NALU invalide en dernière position ne doit provoquer aucune allocation tas");
}

/// CF2a-2 : grand paquet (> 64 Kio) avec NALU valide suivi d'un dernier NALU invalide, lu avec tampon
/// réutilisable pré-alloué -> rejet `InvalidNalu` avec zéro allocation tas.
#[test]
fn given_large_packet_with_invalid_last_nalu_when_read_with_scratch_then_zero_allocation() {
    let mut payload = Vec::new();
    let first_nalu = vec![0x65u8; 80 * 1024];
    payload.extend_from_slice(&(first_nalu.len() as u32).to_be_bytes());
    payload.extend_from_slice(&first_nalu);
    // 2e NALU (dernière position) : préfixe tronqué (2 octets au lieu de 4)
    payload.extend_from_slice(&[0x00, 0x04]);

    let wire = build_video_packet_wire(&payload);
    let mut cursor = Cursor::new(wire.as_slice());
    let mut scratch = Vec::with_capacity(128 * 1024);

    let (res, allocs) = count_allocs(|| {
        read_packet_message_with_scratch(
            &mut cursor,
            &mut scratch,
            MAX_PACKET_QUEUE_ITEMS,
            MAX_PACKET_QUEUE_BYTES,
            Some(4),
        )
    });
    let err = res.unwrap_err();

    assert_eq!(err, PacketError::InvalidNalu);
    assert_eq!(err.to_error_code(), ErrorCode::CorruptMedia);
    assert_eq!(
        allocs, 0,
        "un grand paquet à NALU final invalide ne doit provoquer aucune allocation avec tampon réutilisable"
    );
}

/// CF2a-2 : paquet dépassant la capacité pré-allouée du tampon `scratch` (> 64 Kio) avec dernier
/// NALU invalide -> rejet `FrameTooLarge` (`LimitExceeded`) avant toute croissance de `scratch` et
/// avec zéro allocation tas.
#[test]
fn given_large_packet_exceeding_scratch_capacity_when_read_with_scratch_then_rejected_without_allocation() {
    let mut payload = Vec::new();
    let first_nalu = vec![0x65u8; 200 * 1024];
    payload.extend_from_slice(&(first_nalu.len() as u32).to_be_bytes());
    payload.extend_from_slice(&first_nalu);
    // 2e NALU (dernière position) : longueur hors paquet
    payload.extend_from_slice(&500u32.to_be_bytes());
    payload.extend_from_slice(&[0x41, 0x00]);

    let wire = build_video_packet_wire(&payload);
    let mut cursor = Cursor::new(wire.as_slice());
    let cap = 128 * 1024;
    let mut scratch = Vec::with_capacity(cap);

    let (res, allocs) = count_allocs(|| {
        read_packet_message_with_scratch(
            &mut cursor,
            &mut scratch,
            MAX_PACKET_QUEUE_ITEMS,
            MAX_PACKET_QUEUE_BYTES,
            Some(4),
        )
    });
    let err = res.unwrap_err();

    assert!(
        matches!(err, PacketError::FrameTooLarge { len, max } if len == payload.len() && max == cap),
        "attendu FrameTooLarge avant croissance de scratch, obtenu {err:?}"
    );
    assert_eq!(err.to_error_code(), ErrorCode::LimitExceeded);
    assert_eq!(scratch.capacity(), cap, "scratch ne doit jamais grandir avant validation complète");
    assert_eq!(allocs, 0, "un tampon scratch trop petit doit rejeter sans aucune allocation tas");
}

/// CF2a-2 : un `VideoPacket` reçu alors que la taille de préfixe NALU est inconnue (ex. avant
/// `StreamInit`) via `read_packet_message_with_scratch` doit être rejeté avant toute allocation.
#[test]
fn given_video_packet_before_stream_init_when_read_with_scratch_then_rejected_with_zero_allocation() {
    let payload = vec![0xAAu8; 200 * 1024];
    let wire = build_video_packet_wire(&payload);
    let mut cursor = Cursor::new(wire.as_slice());
    let mut scratch = Vec::with_capacity(256 * 1024);

    let (res, allocs) = count_allocs(|| {
        read_packet_message_with_scratch(
            &mut cursor,
            &mut scratch,
            MAX_PACKET_QUEUE_ITEMS,
            MAX_PACKET_QUEUE_BYTES,
            None,
        )
    });
    let err = res.unwrap_err();

    assert_eq!(
        err,
        PacketError::OutOfSequence { message: PacketKind::VideoPacket, state: PacketState::AwaitStreamInit }
    );
    assert_eq!(err.to_error_code(), ErrorCode::CorruptMedia);
    assert_eq!(allocs, 0, "un VideoPacket avant StreamInit ne doit provoquer aucune allocation tas");
}
