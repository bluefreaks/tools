use crate::place::{Node, Place, decimal};
use crate::policy::{Kind, Policy, Tags, has_value, matches_tag, tag};
use indexmap::IndexSet;
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;

impl Policy {
    pub fn station(&self, tags: &Tags) -> bool {
        has_value(&self.stations.railway_types, tag(tags, "railway"))
            && self.accessible(tags, false)
    }

    pub fn station_name(&self, name: String) -> String {
        let policy = &self.stations;
        if name.is_empty()
            || !policy.name_required.is_match(&name)
            || policy.provisional_name.is_match(&name)
        {
            String::new()
        } else if name.ends_with(&policy.name_suffix) {
            name
        } else {
            name + &policy.name_suffix
        }
    }

    pub fn area_name(&self, tags: &Tags) -> (String, String) {
        let text = self.name(tags);
        if let Some(captures) = self.stations.area_name.captures(&text) {
            (
                self.station_name(captures[1].to_owned()),
                captures[2].to_owned(),
            )
        } else {
            (self.station_name(text), String::new())
        }
    }

    pub fn rail_locality(&self, area: &Tags, station: &Tags, area_line: &str) -> (String, bool) {
        let operator = [
            (area, self.stations.localized_operator.as_str()),
            (station, self.stations.localized_operator.as_str()),
            (area, "operator"),
            (station, "operator"),
        ]
        .iter()
        .map(|(tags, key)| tag(tags, key))
        .find(|value| !value.is_empty())
        .unwrap_or_default();
        let network = [
            (area, self.stations.localized_network.as_str()),
            (area, "network"),
            (station, self.stations.localized_network.as_str()),
            (station, "network"),
        ]
        .iter()
        .map(|(tags, key)| tag(tags, key))
        .find(|value| !value.is_empty())
        .unwrap_or_default();
        let lines = network
            .split(';')
            .filter(|line| self.stations.line_name.is_match(line))
            .take(2)
            .map(|line| self.clean(line))
            .collect::<Vec<_>>();
        let mut services = operator
            .split(';')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .take(2)
            .map(|name| {
                self.stations
                    .operator_aliases
                    .get(name)
                    .map_or(name, String::as_str)
            })
            .filter(|operator| !lines.iter().any(|line| line.starts_with(operator)))
            .collect::<IndexSet<_>>();
        services.extend(lines.iter().map(String::as_str));
        let service = if area_line.is_empty() {
            services.into_iter().collect::<Vec<_>>().join(" ")
        } else {
            area_line.to_owned()
        };

        let mut locality = self.locality(station);
        let mapped = !locality.is_empty();
        if !mapped {
            let article = tag(station, "wikipedia").nfkc().collect::<String>();
            let station_name = self.station_name(self.name(station));
            if let Some(remainder) = article
                .strip_prefix(&self.stations.article_prefix)
                .and_then(|name| name.strip_prefix(&station_name))
                && let Some(captures) = self.stations.article_locality.captures(remainder)
            {
                locality = captures[1].to_owned();
            }
        }
        (self.clean(&format!("{locality} {service}")), mapped)
    }

    pub fn exit_label(
        &self,
        tags: &Tags,
        name: &str,
        station_names: &HashSet<String>,
    ) -> Option<String> {
        if !self.accessible(tags, false) || !self.ground(tags) {
            return None;
        }
        let policy = &self.stations;
        let mapped = self.name(tags);
        let trimmed = if let Some(trimmed) = mapped.strip_prefix(name) {
            trimmed.trim_start()
        } else {
            let raw_station = name.strip_suffix(&policy.name_suffix).unwrap_or(name);
            let prefix = mapped.split(' ').next().unwrap_or_default();
            if mapped
                .char_indices()
                .nth(1)
                .is_some_and(|(index, _)| mapped[index..].contains(&policy.name_suffix))
                || (prefix != raw_station && station_names.contains(prefix))
            {
                return None;
            }
            &mapped
        };

        if self.facilities.restricted_entrance.is_match(trimmed) {
            return None;
        }
        let entrance =
            if policy.explicit_name.is_match(trimmed) && !policy.number_name.is_match(trimmed) {
                trimmed.to_owned()
            } else {
                if !has_value(&policy.entrance_types, tag(tags, "railway"))
                    || tag(tags, "entrance") == "entrance"
                {
                    return None;
                }
                let mut reference = tag(tags, "ref")
                    .nfkc()
                    .collect::<String>()
                    .trim()
                    .to_owned();
                if !policy.number.is_match(&reference) {
                    reference = policy.number_suffix.replace(trimmed, "").nfkc().collect();
                }
                if !policy.number.is_match(&reference) {
                    return None;
                }
                let suffix = if decimal(&reference) {
                    &policy.numeric_label_suffix
                } else {
                    &policy.label_suffix
                };
                reference + suffix
            };
        Some(entrance)
    }

    pub fn station_point(&self, node: &Node, area: &Tags) -> Option<Place> {
        let tags = &node.tags;
        let name = self.station_name(self.name(tags));
        if name.is_empty()
            || matches_tag(tags, &self.stations.surface_exclusions)
            || !self.ground(tags)
        {
            return None;
        }
        let identified = tag(tags, "public_transport") == "station"
            && (!tag(tags, "wikidata").is_empty()
                || !tag(tags, "wikipedia").is_empty()
                || !area.is_empty());
        if tag(tags, "operator").is_empty() && !identified {
            return None;
        }
        let (locality, mapped) = self.rail_locality(area, tags, &self.area_name(area).1);
        let aliases = self.aliases(&[tags, area], &[&name]);
        let mut place = Place::new(Kind::Station, node, name, String::new(), locality, aliases);
        place.mapped_address = mapped;
        Some(place)
    }
}
