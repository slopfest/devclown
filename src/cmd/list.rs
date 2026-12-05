// SPDX-License-Identifier: MIT

//! `devclown list`: the dev boxes and where to reach them.

use anyhow::Result;

use crate::PREFIX;
use crate::api::Api;
use crate::vpc::Vpc;

pub fn run() -> Result<()> {
    let api = Api::new()?;
    let vpc = Vpc::new(&api);

    let mut boxes: Vec<_> = vpc
        .instances()?
        .into_iter()
        .filter(|i| i.vpc.name == PREFIX)
        .collect();
    if boxes.is_empty() {
        eprintln!("no dev boxes");
        return Ok(());
    }
    boxes.sort_by(|a, b| a.name.cmp(&b.name));
    let addresses = vpc.floating_ips()?;

    let mut rows = vec![["NAME", "STATUS", "ZONE", "PROFILE", "ADDRESS"].map(String::from)];
    for instance in &boxes {
        let address = instance
            .vni()
            .ok()
            .and_then(|vni| {
                addresses
                    .iter()
                    .find(|ip| ip.target.as_ref().is_some_and(|t| t.id == vni))
            })
            .map_or("-", |ip| ip.address.as_str());
        rows.push([
            instance.name.clone(),
            instance.status.clone(),
            instance.zone.name.clone(),
            instance.profile.name.clone(),
            address.to_string(),
        ]);
    }

    let mut widths = [0; 5];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.len());
        }
    }
    for row in &rows {
        let line: Vec<String> = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        println!("{}", line.join("  ").trim_end());
    }
    Ok(())
}
