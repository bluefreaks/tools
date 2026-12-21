use crate::{
    place::{Node, Place, normalized},
    policy::{Kind, Policy, tag},
};
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

static QUALIFIED_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A(.+)\([^()]+\)\z").unwrap());

fn distance(first: &Node, second: &Node) -> f64 {
    let latitude = first.location.y();
    let longitude_scale = latitude.to_radians().cos();
    111_195.0
        * (latitude - second.location.y())
            .hypot((first.location.x() - second.location.x()) * longitude_scale)
}

pub fn distinct(policy: &Policy, places: Vec<Place>) -> Vec<Place> {
    let mut groups = IndexMap::<String, Vec<Place>>::new();
    for place in places {
        groups
            .entry(normalized(&place.name))
            .or_default()
            .push(place);
    }
    let mut result = Vec::new();
    for mut group in groups.into_values() {
        group.sort_by(|left, right| right.richness(left));
        let mut distinct: Vec<Place> = Vec::new();
        for place in group {
            let duplicate_threshold = if place.kind == Kind::Station {
                policy.selection.station_duplicate_metres
            } else {
                policy.selection.other_duplicate_metres
            };
            let entrance = normalized(&place.entrance);
            if !distinct.iter().any(|other| {
                entrance == normalized(&other.entrance)
                    && distance(&place.node, &other.node) < duplicate_threshold
            }) {
                distinct.push(place);
            }
        }
        let selected = distinct
            .iter()
            .map(|place| {
                let entrance_threshold = if place.kind == Kind::Station {
                    policy.selection.station_entrance_metres
                } else {
                    policy.selection.other_entrance_metres
                };
                !place.entrance.is_empty()
                    || !distinct.iter().any(|other| {
                        !other.entrance.is_empty()
                            && distance(&place.node, &other.node) < entrance_threshold
                    })
            })
            .collect::<Vec<_>>();
        result.extend(
            distinct
                .into_iter()
                .zip(selected)
                .filter_map(|(place, keep)| keep.then_some(place)),
        );
    }
    result
}

pub fn qualify(
    policy: &Policy,
    mut places: Vec<Place>,
    areas: Vec<Vec<String>>,
    verified: &HashSet<i64>,
) -> Vec<Place> {
    let mut groups = IndexMap::<(String, String), Vec<usize>>::new();
    for (index, (place, levels)) in places.iter_mut().zip(areas).enumerate() {
        let leading = levels.first().map_or("", String::as_str);
        let mut parts: Vec<&str> = Vec::new();
        for level in &levels {
            let label = parts.iter().fold(level.as_str(), |label, prefix| {
                label.strip_prefix(prefix).unwrap_or(label)
            });
            if !label.is_empty() {
                parts.push(label);
            }
        }
        let label = parts.join(&policy.locality_joiner);
        if !verified.contains(&place.node.id)
            && !place.mapped_address
            && !label.is_empty()
            && place.locality != label
            && !place.locality.starts_with(&format!("{label} "))
        {
            let locality = if place.locality == leading {
                ""
            } else {
                place
                    .locality
                    .strip_prefix(&format!("{leading} "))
                    .unwrap_or(&place.locality)
            };
            place.locality = if locality.is_empty() {
                label
            } else {
                format!("{label} {locality}")
            };
        }
        if !leading.is_empty() && place.kind.rail() {
            groups
                .entry((normalized(&place.name), leading.to_owned()))
                .or_default()
                .push(index);
        }
    }
    let stations = &policy.stations;
    for indices in groups.values() {
        let keys = indices
            .iter()
            .map(|&index| {
                places[index]
                    .aliases
                    .iter()
                    .filter(|alias| {
                        stations.alias_share.is_match(alias)
                            && !stations.alias_share_exclusion.is_match(alias)
                    })
                    .map(|alias| normalized(alias))
                    .filter(|alias| !alias.is_empty())
                    .collect::<HashSet<_>>()
            })
            .collect::<Vec<_>>();
        let inherited = indices
            .iter()
            .enumerate()
            .map(|(index, &place)| {
                if keys[index].is_empty() || verified.contains(&places[place].node.id) {
                    return None;
                }
                let mut aliases = places[place]
                    .aliases
                    .iter()
                    .cloned()
                    .collect::<IndexSet<_>>();
                for (donor, &donor_place) in indices.iter().enumerate() {
                    if !keys[index].is_disjoint(&keys[donor]) {
                        aliases.extend(places[donor_place].aliases.iter().cloned());
                    }
                }
                Some(aliases.into_iter().collect::<Vec<_>>())
            })
            .collect::<Vec<_>>();
        for (&index, aliases) in indices.iter().zip(inherited) {
            if let Some(aliases) = aliases
                && aliases.len() != places[index].aliases.len()
            {
                places[index].aliases = aliases;
            }
        }
    }
    places
}

pub fn remove_ambiguous(places: Vec<Place>) -> Vec<Place> {
    let mut visible = IndexMap::new();
    for place in places {
        let key = [
            normalized(&place.name),
            normalized(&place.entrance),
            normalized(&place.locality),
        ];
        visible
            .entry(key)
            .and_modify(|entry| *entry = None)
            .or_insert(Some(place));
    }
    visible.into_values().flatten().collect()
}

pub fn consolidate(policy: &Policy, mut places: Vec<Place>) -> Vec<Place> {
    let mut groups = IndexMap::<(i64, String), Vec<usize>>::new();
    for (index, place) in places.iter().enumerate() {
        if !place.entrance.is_empty() {
            groups
                .entry((place.node.id, normalized(&place.entrance)))
                .or_default()
                .push(index);
        }
    }
    let mut removed = HashSet::new();
    for group in groups.values().filter(|group| group.len() >= 2) {
        let building = group
            .iter()
            .any(|&index| places[index].mapped_building && places[index].kind != Kind::Park);
        let names = group
            .iter()
            .map(|&index| {
                let place = &places[index];
                (
                    (
                        place.kind,
                        normalized(&place.name),
                        normalized(&place.locality),
                    ),
                    index,
                )
            })
            .collect::<HashMap<_, _>>();
        for &index in group {
            let place = &places[index];
            if building
                && place.kind == Kind::Park
                && place.entrance == policy.facilities.main_entrance_label
                && policy
                    .names
                    .iter()
                    .all(|key| tag(&place.node.tags, key).is_empty())
            {
                removed.insert(index);
                continue;
            }
            let name = normalized(&place.name);
            if let Some(qualified) = QUALIFIED_NAME.captures(&name)
                && let Some(&base) = names.get(&(
                    place.kind,
                    qualified[1].to_owned(),
                    normalized(&place.locality),
                ))
                && !removed.contains(&base)
            {
                let mut aliases = places[base]
                    .aliases
                    .iter()
                    .cloned()
                    .collect::<IndexSet<_>>();
                aliases.insert(place.name.clone());
                aliases.extend(place.aliases.iter().cloned());
                places[base].aliases = aliases.into_iter().collect();
                removed.insert(index);
            }
        }
    }
    places
        .into_iter()
        .enumerate()
        .filter_map(|(index, place)| (!removed.contains(&index)).then_some(place))
        .collect()
}
