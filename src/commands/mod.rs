pub mod music;

pub fn all() -> Vec<poise::Command<crate::state::Data, crate::state::Error>> {
    vec![
        music::play(),
        music::previous(),
        music::skip(),
        music::stop(),
        music::pause(),
        music::resume(),
        music::queue(),
        music::nowplaying(),
        music::loop_track(),
        music::shuffle(),
        music::volume(),
        music::lyrics(),
        music::sponsorblock(),
        music::autoplay(),
        music::crossfade(),
        music::restart(),
    ]
}
