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
    fn live(dialogue: &mut Dialogue, slot: usize, channel: u8, queues: &mut Vec<crate::audio::sink::Output>) {
        let (sink, queue) = Sink::new_idle();
        sink.append(rodio::buffer::SamplesBuffer::new(1, 22050, vec![0.1; 16]));
        dialogue.set(slot, channel, sink);
        queues.push(queue);
    }
    #[test]
    fn story_lines_interrupt_only_the_story_channel() {
        let mut dialogue = Dialogue::default();
        let mut queues = Vec::new();
        let mut live = |d: &mut Dialogue, slot, channel| live(d, slot, channel, &mut queues);
        live(&mut dialogue, 0, 2);
        live(&mut dialogue, 1, STORY_CHANNEL);
        live(&mut dialogue, 2, 3);
        // A new story line takes the story slot back; the other voices stay.
        assert_eq!(dialogue.first_free(STORY_CHANNEL), Some(1));
        let channels = |d: &Dialogue| d.0.iter().map(|s| s.as_ref().map(|(c, _)| *c)).collect::<Vec<_>>();
        assert_eq!(channels(&dialogue), [Some(2), None, Some(3), None]);
        live(&mut dialogue, 1, STORY_CHANNEL);
        // Non-story voices never displace the story or each other.
        assert_eq!(dialogue.first_free(4), Some(3));
        live(&mut dialogue, 3, 4);
        assert_eq!(dialogue.first_free(5), None);
        assert!(dialogue.story().is_some(), "a rejected voice must not stop the story");
        // Stopping the story leaves the other three slots running.
        dialogue.stop(STORY_CHANNEL);
        assert_eq!(channels(&dialogue), [Some(2), None, Some(3), Some(4)]);
        assert_eq!(dialogue.first_free(5), Some(1));
    }
}
