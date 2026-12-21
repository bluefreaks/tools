use crate::place::{Node, Place};
use crate::policy::{Kind, Policy, Tags, has_value, matches_tag, tag};

impl Policy {
    pub fn facility_kind(&self, tags: &Tags) -> Option<Kind> {
        let policy = &self.facilities;
        let kind = if matches_tag(tags, &policy.shops) {
            Kind::Shop
        } else if matches_tag(tags, &policy.parks) {
            Kind::Park
        } else if matches_tag(tags, &policy.facilities) {
            Kind::Facility
        } else {
            return None;
        };
        let name = self.name(tags);
        if name.is_empty() || !self.accessible(tags, true) {
            return None;
        }
        if kind == Kind::Facility
            && policy.restricted_facility.is_match(&name)
            && !matches!(tag(tags, "access"), "public" | "yes")
        {
            return None;
        }
        Some(kind)
    }

    pub fn facility_entrance(&self, tags: &Tags, node: &Node, kind: Kind) -> Option<Place> {
        let policy = &self.facilities;
        let name = self.name(tags);
        let mut entrance = self.name(&node.tags);
        if !self.accessible(&node.tags, true)
            || !self.ground(&node.tags)
            || has_value(&self.stations.entrance_types, tag(&node.tags, "railway"))
            || tag(&node.tags, "barrier") == "ticket_gate"
            || policy.restricted_entrance.is_match(&entrance)
        {
            return None;
        }
        if entrance.is_empty() || !policy.named_entrance.is_match(&entrance) {
            if tag(&node.tags, "entrance") != "main" {
                return None;
            }
            entrance = policy.main_entrance_label.clone();
        }
        let entrance = entrance
            .strip_prefix(&name)
            .unwrap_or(&entrance)
            .trim_start()
            .to_owned();
        if entrance.is_empty() {
            return None;
        }
        let mut locality = self.locality(tags);
        if locality.is_empty() {
            locality = self.locality(&node.tags);
        }
        let mapped = !locality.is_empty();
        let aliases = self.aliases(&[tags, &node.tags], &[&name, &entrance]);
        let mut place = Place::new(kind, node, name, entrance, locality, aliases);
        place.mapped_building = node_building(tags);
        place.mapped_address = mapped;
        Some(place)
    }

    pub fn facility_point(&self, node: &Node) -> Option<Place> {
        let name = self.name(&node.tags);
        let locality = self.locality(&node.tags);
        if locality.is_empty()
            || !self.facilities.standalone_name.is_match(&name)
            || !self.ground(&node.tags)
        {
            return None;
        }
        let aliases = self.aliases(&[&node.tags], &[&name]);
        let mut place = Place::new(Kind::Facility, node, name, String::new(), locality, aliases);
        place.mapped_address = true;
        Some(place)
    }

    pub fn landmark(&self, node: &Node) -> Option<Place> {
        let tags = &node.tags;
        let name = self.name(tags);
        let policy = &self.landmarks;
        if name.is_empty()
            || has_value(&policy.ignored_names, &name)
            || !self.accessible(tags, false)
            || !self.ground(tags)
            || matches_tag(tags, &policy.excluded_features)
        {
            return None;
        }
        let tourism = tag(tags, "tourism");
        let historic = tag(tags, "historic");
        let statue = has_value(&policy.statue_types, tag(tags, "artwork_type"))
            || has_value(&policy.statue_types, tag(tags, "memorial"));
        let reference = !tag(tags, "wikidata").is_empty() || !tag(tags, "wikipedia").is_empty();
        let named_viewpoint =
            tourism == "viewpoint" && (reference || policy.viewpoint_name.is_match(&name));
        let monument = reference && has_value(&policy.monument_types, historic);
        let artwork = (tourism == "artwork" || historic == "memorial")
            && (reference || (statue && policy.statue_name.is_match(&name)));
        let meeting_artwork = tourism == "artwork" && policy.meeting_artwork_name.is_match(&name);
        if !(named_viewpoint || monument || artwork || meeting_artwork) {
            return None;
        }
        let locality = self.locality(tags);
        let mapped = !locality.is_empty();
        let aliases = self.aliases(&[tags], &[&name]);
        let mut place = Place::new(Kind::Landmark, node, name, String::new(), locality, aliases);
        place.mapped_address = mapped;
        Some(place)
    }
}

fn node_building(tags: &Tags) -> bool {
    tags.get("building")
        .is_some_and(|value| !matches!(value.as_str(), "no" | "construction" | "proposed"))
}
