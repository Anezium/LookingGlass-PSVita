//! The dialogue lane owns four decoder slots. Subtitles own their own clock.
use super::Sink;

pub(super) const STORY_CHANNEL: u8 = 9;
pub(super) struct Dialogue([Option<(u8, Sink)>; 4]);
impl Default for Dialogue {
    fn default() -> Self { Self(std::array::from_fn(|_| None)) }
}
impl Dialogue {
    pub(super) fn first_free(&mut self, channel: u8) -> Option<usize> {
        for slot in &mut self.0 {
            if slot.as_ref().is_some_and(|(active, sink)| sink.empty()
                || channel == STORY_CHANNEL && *active == STORY_CHANNEL)
            {
                if let Some((_, sink)) = slot.take() { sink.stop(); }
            }
        }
        self.0.iter().position(Option::is_none)
    }
    pub(super) fn set(&mut self, slot: usize, channel: u8, sink: Sink) {
        self.0[slot] = Some((channel, sink));
    }
    pub(super) fn stop(&mut self, channel: u8) {
        for slot in &mut self.0 {
            if slot.as_ref().is_some_and(|(active, _)| *active == channel) {
                if let Some((_, sink)) = slot.take() { sink.stop(); }
            }
        }
    }
    pub(super) fn sinks(&self) -> impl Iterator<Item = &Sink> {
        self.0.iter().flatten().map(|(_, sink)| sink)
    }
    #[cfg(test)]
    pub(super) fn story(&self) -> Option<&Sink> {
        self.0.iter().flatten().find_map(|(c, sink)| (*c == STORY_CHANNEL).then_some(sink))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dialogue_replaces_channel_nine_and_rejects_a_fifth_live_channel() {
        let mut dialogue = Dialogue::default();
        let mut outputs = Vec::new();
        for (index, channel) in [2, STORY_CHANNEL, 3, 4].into_iter().enumerate() {
            assert_eq!(dialogue.first_free(channel), Some(index));
            let (sink, queue) = Sink::new_idle();
            sink.append(rodio::buffer::SamplesBuffer::new(1, 22050, vec![0.1; 16]));
            dialogue.set(index, channel, sink);
            outputs.push(queue);
        }
        assert_eq!(dialogue.first_free(5), None);
        assert_eq!(dialogue.first_free(STORY_CHANNEL), Some(1));
        assert_eq!(dialogue.sinks().count(), 3);
    }
}
