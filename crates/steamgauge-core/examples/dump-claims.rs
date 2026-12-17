fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app_id: u32 = std::env::args()
        .nth(1)
        .and_then(|one| one.parse().ok())
        .ok_or("usage: dump-claims <app id>")?;
    let out = std::env::var("OUT_DIR_DATA").unwrap_or_else(|_| "data".to_owned());
    let snapshot = steamgauge_core::embed::latest_snapshot(std::path::Path::new(&out), app_id)?;

    let mut buffer = String::new();
    steamgauge_core::capture::for_each_body(&snapshot, |id, _, text| {
        for (at, claim) in steamgauge_core::claims::claims_of(text) {
            buffer.push_str(id);
            buffer.push('\t');
            buffer.push_str(&at.start.to_string());
            buffer.push(':');
            buffer.push_str(&at.end.to_string());
            buffer.push('\t');
            buffer.push_str(&claim.replace('\n', "\\n").replace('\r', ""));
            buffer.push('\n');
        }
        Ok(())
    })?;
    print!("{buffer}");
    Ok(())
}
