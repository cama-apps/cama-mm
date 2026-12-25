use super::*;

fn victim(role: Role) -> Player {
    Player {
        discord_id: 999,
        guild_id: 42,
        role,
        is_godfather: false,
        hero_name: "Pudge".to_owned(),
        is_alive: true,
        eliminated_phase: None,
    }
}

#[test]
fn test_death_narration_includes_role_and_hero() {
    let text =
        MafiaFlavorService::new(0).death_narration(&victim(Role::Townie), "Server Victim", false);
    assert!(text.contains("Pudge"));
    assert!(text.contains("Townie"));
    assert!(text.contains("Server Victim"));
    assert!(!text.contains("<@"));
}

#[test]
fn all_templates_render_without_unexpanded_player_tokens() {
    let service = MafiaFlavorService::new(0);
    let victim = victim(Role::Bookie);
    for _ in 0..DEATH.len() * 2 {
        let rendered = service.death_narration(&victim, "Victim", false);
        assert!(!rendered.contains("{hero}"));
        assert!(!rendered.contains("{name}"));
        assert!(!rendered.contains("{role}"));
    }
}
