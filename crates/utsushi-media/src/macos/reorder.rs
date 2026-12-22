//! Remise des images décodées dans l'ordre d'affichage : VideoToolbox les rend dans l'ordre du fichier.

use std::collections::VecDeque;

#[derive(Debug)]
pub(super) struct Reorder<T> {
    /// Images encore retenues, triées par heure.
    waiting: Vec<(i64, T)>,
    ready: VecDeque<(i64, T)>,
    depth: usize,
}

impl<T> Reorder<T> {
    pub(super) fn new(depth: usize) -> Reorder<T> {
        Reorder { waiting: Vec::new(), ready: VecDeque::new(), depth }
    }

    pub(super) fn push(&mut self, pts_us: i64, image: T) {
        let place = self.waiting.partition_point(|(pts, _)| *pts <= pts_us);
        self.waiting.insert(place, (pts_us, image));
        self.release(self.depth);
    }

    /// Rien de ce qui est retenu ne peut plus être précédé par une image à venir.
    pub(super) fn flush(&mut self) {
        self.release(0);
    }

    /// Le flux annonce une nouvelle profondeur ; jamais réduite, pour ne pas rendre trop tôt les images déjà là.
    pub(super) fn grow(&mut self, depth: usize) {
        self.depth = self.depth.max(depth);
    }

    /// Une image est arrivée trop tard : en retenir une de plus.
    pub(super) fn deepen(&mut self) {
        self.depth = (self.depth + 1).min(utsushi_ipc::h264::MAX_REORDER);
    }

    pub(super) fn clear(&mut self) {
        self.waiting.clear();
        self.ready.clear();
    }

    /// Heure de la prochaine image à afficher, si elle est sûre.
    pub(super) fn next_pts(&self) -> Option<i64> {
        self.ready.front().map(|(pts, _)| *pts)
    }

    pub(super) fn pop(&mut self) -> Option<(i64, T)> {
        self.ready.pop_front()
    }

    fn release(&mut self, kept: usize) {
        let released = self.waiting.len().saturating_sub(kept);
        self.ready.extend(self.waiting.drain(..released));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(queue: &mut Reorder<char>) -> String {
        std::iter::from_fn(|| queue.pop()).map(|(_, image)| image).collect()
    }

    #[test]
    fn images_come_out_in_display_order_as_soon_as_it_is_certain() {
        let mut queue = Reorder::new(2);
        for (pts, image, expected) in [(0, 'I', ""), (30, 'P', ""), (10, 'b', "I"), (20, 'c', "b"), (60, 'Q', "c")] {
            queue.push(pts, image);
            assert_eq!(drain(&mut queue), expected, "{image}");
        }
        queue.flush();
        assert_eq!(queue.next_pts(), Some(30));
        assert_eq!(drain(&mut queue), "PQ");
        assert_eq!(queue.next_pts(), None);
    }

    #[test]
    fn a_stream_without_reordering_adds_no_delay() {
        let mut queue = Reorder::new(0);
        queue.push(5, 'a');
        assert_eq!(queue.next_pts(), Some(5));
        queue.grow(1);
        queue.grow(0);
        assert_eq!(queue.depth, 1);
        queue.push(6, 'b');
        assert_eq!(drain(&mut queue), "a");
        queue.clear();
        queue.flush();
        assert_eq!(drain(&mut queue), "");
    }
}
