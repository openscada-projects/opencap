//! The address space of one device (Python `_add_device`): channel and device folders, one folder
//! per tag group, a variable per enabled tag. Pure: the server turns the plan into nodes.

use std::collections::HashSet;

use opcua::types::DataTypeId;

use opencap_core::config::{Device, Tag};

use crate::values::data_type_id;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPlan {
    /// the NodeId string, `<channel>.<device>.<group path>`
    pub path: String,
    pub name: String,
    pub parent: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VarPlan {
    pub tag: String,
    /// the NodeId string
    pub path: String,
    pub name: String,
    pub parent: String,
    pub data_type: DataTypeId,
    pub description: Option<String>,
    /// scaled tags are AnalogItemType: `EURange` and `EngineeringUnits` are their properties
    pub analog: bool,
    /// `(low, high)` of the engineering range of a scaled tag, sorted (`eng_lo` may be above `eng_hi`)
    pub eu_range: Option<(f64, f64)>,
    pub units: Option<String>,
    /// `[n]` or `[rows, cols]` of an array tag (D-471): the variable's ValueRank and ArrayDimensions
    pub dims: Option<Vec<u32>>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DevicePlan {
    /// `<channel>.<device name>`: the device folder's NodeId string
    pub base: String,
    pub folders: Vec<FolderPlan>,
    pub vars: Vec<VarPlan>,
    /// tag name -> why it has no node
    pub skipped: Vec<(String, String)>,
}

/// The NodeId string of a device's folder.
pub fn device_base(dev: &Device) -> String {
    format!("{}.{}", dev.channel, dev.name)
}

/// The NodeId string of a tag, e.g. `SITE.PLC.LTI002.Pv`.
pub fn tag_path(dev: &Device, tag: &str) -> String {
    format!("{}.{tag}", device_base(dev))
}

pub fn plan_device(dev: &Device) -> DevicePlan {
    let base = device_base(dev);
    let mut plan = DevicePlan { base: base.clone(), ..Default::default() };
    let mut folders: HashSet<String> = HashSet::from([base.clone()]);
    let mut variables: HashSet<String> = HashSet::new();
    let mut tags: Vec<&Tag> = dev.tags.iter().filter(|t| t.enabled).collect();
    tags.sort_by_key(|t| t.name.matches('.').count()); // stable: fewest groups first
    for tag in tags {
        let parts: Vec<&str> = tag.name.split('.').collect();
        let groups: Vec<String> = (0..parts.len() - 1).map(|k| format!("{base}.{}", parts[..=k].join("."))).collect();
        let path = format!("{base}.{}", tag.name);
        let clash = groups
            .iter()
            .find(|g| variables.contains(*g))
            .cloned()
            .or_else(|| folders.contains(&path).then(|| path.clone()));
        if let Some(c) = clash {
            plan.skipped.push((tag.name.clone(), format!("{c} is both a tag and a tag group")));
            continue;
        }
        let mut parent = base.clone();
        for (part, group) in parts[..parts.len() - 1].iter().zip(&groups) {
            if folders.insert(group.clone()) {
                plan.folders.push(FolderPlan {
                    path: group.clone(),
                    name: (*part).to_string(),
                    parent: parent.clone(),
                });
            }
            parent = group.clone();
        }
        variables.insert(path.clone());
        plan.vars.push(VarPlan {
            tag: tag.name.clone(),
            path,
            name: parts[parts.len() - 1].to_string(),
            parent,
            data_type: data_type_id(tag),
            description: tag.description.clone().filter(|d| !d.is_empty()),
            analog: tag.scale.is_some(),
            eu_range: tag.scale.as_ref().map(|s| (s.eng_lo.min(s.eng_hi), s.eng_lo.max(s.eng_hi))),
            units: tag.scale.as_ref().and_then(|s| s.units.clone()).filter(|u| !u.is_empty()),
            dims: opencap_core::config::arrays::tag_dims(&dev.driver, tag).ok().flatten(),
        });
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencap_core::config::{DType, Scale};

    #[test]
    fn a_scaled_tag_carries_its_range_and_units_sorted() {
        let mut level = Tag::new("Level", "40001", DType::Uint16);
        level.scale = Some(Scale { eng_lo: 100.0, eng_hi: 0.0, units: Some("%".into()), ..Scale::default() });
        let plain = Tag::new("Raw", "40002", DType::Uint16);
        let dev = Device::new("S/P", "S", "P", "modbus_tcp", "192.0.2.1", 502, vec![level, plain]);
        let plan = plan_device(&dev);
        let by = |n: &str| plan.vars.iter().find(|v| v.tag == n).unwrap().clone();
        let (l, r) = (by("Level"), by("Raw"));
        assert_eq!((l.analog, l.eu_range, l.units.as_deref()), (true, Some((0.0, 100.0)), Some("%")));
        assert_eq!((r.analog, r.eu_range, r.units), (false, None, None));
    }

    #[test]
    fn an_array_tag_carries_its_shape_from_the_field_or_the_address() {
        let field = Tag { array: Some(vec![2, 3]), ..Tag::new("Grid", "40001", DType::Int16) };
        let suffix = Tag::new("Row", "40010[4]", DType::Float32);
        let single = Tag::new("One", "40020", DType::Int16);
        let dev = Device::new("S/P", "S", "P", "modbus_tcp", "192.0.2.1", 502, vec![field, suffix, single]);
        let plan = plan_device(&dev);
        let dims = |n: &str| plan.vars.iter().find(|v| v.tag == n).unwrap().dims.clone();
        assert_eq!((dims("Grid"), dims("Row"), dims("One")), (Some(vec![2, 3]), Some(vec![4]), None));
    }
}
