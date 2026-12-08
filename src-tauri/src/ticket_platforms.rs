use crate::http::{self, first, string, Account};
use reqwest::{header, Client, RequestBuilder};
use serde_json::{json, Value};

const MAOYAN: &str = "https://wx.maoyan.com";
const FENWANDAO: &str = "https://api.livelab.com.cn";
const PIAOXINGQIU: &str = "https://m.piaoxingqiu.com";

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum StockState {
    Available,
    Unavailable,
    Unknown,
}

pub fn supported(platform: &str) -> bool {
    matches!(platform, "maoyan" | "fenwandao" | "piaoxingqiu")
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        && id != "0"
}

fn origin(platform: &str) -> Result<&'static str, String> {
    match platform {
        "maoyan" => Ok(MAOYAN),
        "fenwandao" => Ok(FENWANDAO),
        "piaoxingqiu" => Ok(PIAOXINGQIU),
        _ => Err("不支持的监控平台".into()),
    }
}

fn token(account: &Value) -> String {
    let value = string(&account["token"]);
    value
        .trim()
        .strip_prefix("Bearer ")
        .unwrap_or(value.trim())
        .to_string()
}

pub fn client(platform: &str, account: &Value) -> Result<Client, String> {
    if !account.is_object() {
        return Err("监控账号配置不完整".into());
    }
    let value = token(account);
    if matches!(platform, "maoyan" | "fenwandao") && value.is_empty() {
        return Err("请填写该平台本人账号的 Token".into());
    }
    if value.len() > 16_384 || value.chars().any(char::is_control) {
        return Err("Token 包含无效字符或过长".into());
    }
    if platform == "fenwandao" {
        header::HeaderValue::from_str(&format!("Bearer {value}"))
            .map_err(|_| "Token 包含无效字符")?;
    }
    let connection = Account {
        cookie: string(&account["cookie"]),
        proxy: string(&account["proxy"]),
        subscription_id: string(&account["subscriptionId"]),
        subscription_node_id: string(&account["subscriptionNodeId"]),
    };
    http::monitor_client(&connection, origin(platform)?)
}

fn request(
    client: &Client,
    platform: &str,
    account: &Value,
    path: &str,
) -> Result<RequestBuilder, String> {
    let request = client.get(format!("{}{path}", origin(platform)?));
    Ok(match platform {
        "maoyan" => maoyan_headers(request)
            .query(&[("token", token(account)), ("clientPlatform", "2".into())]),
        "fenwandao" => request
            .bearer_auth(token(account))
            .header("xweb_xhr", "1")
            .header(
                header::REFERER,
                "https://servicewechat.com/wx5a8f481d967649eb/70/page-frame.html",
            ),
        "piaoxingqiu" => request
            .header("ver", "3.1.5")
            .header("src", "weixin_mini")
            .header("terminal-src", "WEIXIN_MINI")
            .header("merchant-id", "6267a80eed218542786f1494")
            .header(
                header::REFERER,
                "https://servicewechat.com/wxad60dd8123a62329/238/page-frame.html",
            ),
        _ => return Err("不支持的监控平台".into()),
    })
}

fn maoyan_headers(request: RequestBuilder) -> RequestBuilder {
    request
        .header("X-Channel-ID", "70001")
        .header("version", "wallet-v5.10.9")
        .header("X-Requested-With", "wxapp")
        .header("x-wxa-referer", "pages/show/detail/v2/index")
        .header("x-wxa-page", "pages/showsubs/ticket-level/v2/index")
        .header(
            header::REFERER,
            "https://servicewechat.com/wxdbb4c5f1b8ee7da1/1557/page-frame.html",
        )
}

fn explicitly_false(value: &Value) -> bool {
    *value == false
        || matches!(
            string(value).trim().to_ascii_lowercase().as_str(),
            "false" | "0"
        )
}

fn explicitly_true(value: &Value) -> bool {
    *value == true
        || matches!(
            string(value).trim().to_ascii_lowercase().as_str(),
            "true" | "1"
        )
}

fn data(raw: Value, platform: &str) -> Result<Value, String> {
    let code = string(first(&raw, &["statusCode", "code"]));
    let successful = match platform {
        "fenwandao" => code == "10000",
        "piaoxingqiu" => code == "200",
        "maoyan" => code.is_empty() || matches!(code.as_str(), "0" | "200"),
        _ => false,
    };
    if !successful || explicitly_false(&raw["success"]) || raw["data"].is_null() {
        return Err("平台未返回有效数据，请检查活动编号、Token 或在官方页面完成验证".into());
    }
    Ok(raw["data"].clone())
}

async fn get(
    client: &Client,
    platform: &str,
    account: &Value,
    path: &str,
) -> Result<Value, String> {
    data(
        http::json(request(client, platform, account, path)?).await?,
        platform,
    )
}

fn quantity(value: &Value) -> Option<i64> {
    countdown(value).filter(|n| *n >= 0)
}

fn countdown(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

fn blocked_label(label: &str) -> bool {
    [
        "售罄",
        "售完",
        "无票",
        "缺货",
        "无货",
        "不可售",
        "不可购",
        "未开售",
        "未开始",
        "即将开售",
        "停售",
        "已结束",
        "已取消",
        "下架",
        "候补",
        "登记",
    ]
    .iter()
    .any(|word| label.contains(word))
}

fn blocked(item: &Value) -> bool {
    ["statusText", "saleStatusText", "buttonText", "buyBtnText"]
        .iter()
        .any(|key| blocked_label(&string(&item[*key])))
        || item["tags"]
            .as_array()
            .is_some_and(|tags| tags.iter().any(|tag| blocked_label(&string(&tag["tag"]))))
        || ["canBuy", "enable", "enabled"]
            .iter()
            .any(|key| explicitly_false(&item[*key]))
}

fn maoyan_state(ticket: &Value) -> StockState {
    if blocked(ticket) {
        return StockState::Unavailable;
    }
    let status = &ticket["showStatus"];
    if !status.is_null() && quantity(status) != Some(2) {
        return StockState::Unknown;
    }
    match &ticket["remainingStock"] {
        Value::Bool(true) => StockState::Available,
        Value::Bool(false) => StockState::Unavailable,
        value => stock_count(value),
    }
}

fn stock_count(value: &Value) -> StockState {
    match quantity(value) {
        Some(0) => StockState::Unavailable,
        Some(_) => StockState::Available,
        None => StockState::Unknown,
    }
}

fn fenwandao_state(ticket: &Value, countdown: Option<i64>) -> StockState {
    if blocked(ticket) || countdown.is_some_and(|value| value > 0) {
        return StockState::Unavailable;
    }
    let stock = quantity(first(ticket, &["remainingStock", "stock", "stockNum"]));
    if stock == Some(0) || quantity(&ticket["display"]).is_some_and(|value| value != 1) {
        return StockState::Unavailable;
    }
    if countdown.is_none() {
        return StockState::Unknown;
    }
    if stock.is_some_and(|value| value > 0) || quantity(&ticket["display"]) == Some(1) {
        StockState::Available
    } else {
        StockState::Unknown
    }
}

fn pxq_state(ticket: &Value, session: &Value) -> StockState {
    pxq_status(ticket, session).0
}

fn pxq_status(ticket: &Value, session: &Value) -> (StockState, &'static str) {
    if blocked(ticket) || blocked(session) {
        return (StockState::Unavailable, "暂无可购余票");
    }
    let status = session["sessionStatus"].as_str().unwrap_or_default();
    match status {
        "DISABLED" => return (StockState::Unavailable, "停售"),
        "CANCELED" => return (StockState::Unavailable, "已取消"),
        "DELAY" => return (StockState::Unavailable, "延期"),
        _ => {}
    }
    let countdown = countdown(&session["sessionSaleTimeCountdown"]);
    if status == "PENDING"
        || countdown.is_some_and(|value| value > 0)
        || explicitly_false(&ticket["saleStarted"])
        || explicitly_true(&session["allSeatPlansNotBeginSale"])
    {
        return (StockState::Unavailable, "未开售");
    }
    let stock = stock_count(&ticket["canBuyCount"]);
    if matches!(status, "SOLD_OUT" | "LACK_OF_TICKET")
        || explicitly_true(&session["hasSessionSoldOut"])
        || stock == StockState::Unavailable
    {
        return (StockState::Unavailable, "暂无可购余票");
    }
    if explicitly_true(&ticket["isStopSale"]) || explicitly_true(&ticket["channelHideFlag"]) {
        return (StockState::Unavailable, "暂不可购");
    }
    if stock == StockState::Available
        && (matches!(status, "ON_SALE" | "PRE_SALE")
            || (status.is_empty() && countdown.is_some_and(|value| value <= 0)))
    {
        (StockState::Available, "有票")
    } else {
        (StockState::Unknown, "状态未知")
    }
}

fn array<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    value[key]
        .as_array()
        .ok_or_else(|| "平台返回的场次或票档数据不完整".into())
}

fn fenwandao_screens(data: &Value) -> Result<Vec<&Value>, String> {
    let mut screens = Vec::new();
    for group in array(data, "performInfos")? {
        screens.extend(array(group, "performInfo")?);
    }
    Ok(screens)
}

fn name(item: &Value, keys: &[&str], fallback: &str) -> String {
    let value = string(first(item, keys));
    if value.is_empty() {
        fallback.to_string()
    } else {
        value
    }
}

fn cents(value: &Value) -> Option<i64> {
    let amount = value
        .as_f64()
        .or_else(|| value.as_str()?.parse::<f64>().ok())?;
    if amount.is_finite() && (0.0..=90_000_000_000.0).contains(&amount) {
        Some((amount * 100.0).round() as i64)
    } else {
        None
    }
}

fn ticket(id: &Value, title: String, price: &Value, state: StockState) -> Value {
    json!({
        "id": string(id), "name": title, "price": cents(price),
        "status": match state {
            StockState::Available => "可购",
            StockState::Unavailable => "暂无可购余票",
            StockState::Unknown => "状态未知",
        },
    })
}

fn normalized_project(platform: &str, project_id: &str, raw: &Value, screens: Vec<Value>) -> Value {
    json!({
        "id": project_id,
        "name": name(raw, &["projectName", "showName", "name"], &format!("{} {project_id}", match platform {
            "maoyan" => "猫眼", "fenwandao" => "纷玩岛", _ => "票星球",
        })),
        "venue": string(first(raw, &["venueName", "venue", "address"])),
        "image": string(first(raw, &["posterUrl", "poster", "imageUrl", "cover"])),
        "screens": screens,
        "dates": [],
    })
}

async fn maoyan_tickets(
    client: &Client,
    account: &Value,
    project_id: &str,
    screen_id: &str,
) -> Result<Value, String> {
    let request = request(client, "maoyan", account, "/my/odea/show/tickets")?
        .query(&[("projectId", project_id), ("showId", screen_id)]);
    data(http::json(request).await?, "maoyan")
}

fn maoyan_tiers(details: &Value) -> Result<Vec<Value>, String> {
    Ok(array(details, "ticketsVO")?
        .iter()
        .filter(|item| valid_id(&string(&item["ticketId"])))
        .map(|item| {
            let price = first(&item["ticketPriceVO"], &["sellPrice", "ticketPrice"]);
            let fallback = if price.is_null() {
                string(&item["ticketId"])
            } else {
                format!("{} 元", string(price))
            };
            ticket(
                &item["ticketId"],
                name(item, &["ticketName", "description", "name"], &fallback),
                price,
                maoyan_state(item),
            )
        })
        .collect())
}

async fn fenwandao_performs(
    client: &Client,
    account: &Value,
    project_id: &str,
) -> Result<Value, String> {
    let request = request(
        client,
        "fenwandao",
        account,
        "/performance/app/project/get_performs",
    )?
    .query(&[("project_id", project_id), ("retry", "false")]);
    data(http::json(request).await?, "fenwandao")
}

fn pxq_path(project_id: &str, suffix: &str) -> String {
    format!("/cyy_gatewayapi/show/pub/v3/show/{project_id}/{suffix}")
}

fn pxq_merge_inventory(details: &Value, inventory: &Value) -> Result<Value, String> {
    let inventory = array(inventory, "seatPlans")?;
    let mut merged = details.clone();
    let tickets: Vec<_> = array(details, "seatPlans")?
        .iter()
        .filter(|item| valid_id(&string(&item["seatPlanId"])))
        .map(|item| {
            let mut item = item.as_object().unwrap().clone();
            item.remove("canBuyCount");
            if let Some(stock) = inventory
                .iter()
                .find(|stock| string(&stock["seatPlanId"]) == string(&item["seatPlanId"]))
                .and_then(Value::as_object)
            {
                for (key, value) in stock {
                    if !value.is_null() {
                        item.insert(key.clone(), value.clone());
                    }
                }
            }
            Value::Object(item)
        })
        .collect();
    merged["seatPlans"] = json!(tickets);
    Ok(merged)
}

async fn pxq_inventory(
    client: &Client,
    account: &Value,
    project_id: &str,
    screen_id: &str,
) -> Result<Value, String> {
    let static_path = pxq_path(
        project_id,
        &format!("show_session/{screen_id}/seat_plans_static_data"),
    );
    let dynamic_path = pxq_path(
        project_id,
        &format!("show_session/{screen_id}/seat_plans_dynamic_data"),
    );
    let (details, inventory) = tokio::try_join!(
        get(client, "piaoxingqiu", account, &static_path),
        get(client, "piaoxingqiu", account, &dynamic_path),
    )?;
    pxq_merge_inventory(&details, &inventory)
}

fn pxq_tickets(inventory: &Value, session: Option<&Value>) -> Result<Vec<Value>, String> {
    Ok(array(inventory, "seatPlans")?
        .iter()
        .map(|item| {
            let (state, status) = session
                .map(|session| pxq_status(item, session))
                .unwrap_or((StockState::Unknown, "状态未知"));
            let mut result = ticket(
                &item["seatPlanId"],
                name(item, &["seatPlanName"], &string(&item["seatPlanId"])),
                first(item, &["originalPrice", "price", "seatPlanPrice"]),
                state,
            );
            result["status"] = json!(status);
            result
        })
        .collect())
}

#[tauri::command]
pub async fn monitor_project(
    platform: String,
    project_id: String,
    account: Value,
) -> Result<Value, String> {
    if !valid_id(&project_id) {
        return Err("活动编号无效".into());
    }
    let client = client(&platform, &account)?;
    let mut screens = Vec::new();
    let raw = match platform.as_str() {
        "maoyan" => {
            let request = maoyan_headers(client.post(format!("{MAOYAN}/my/odea/project/shows")))
                .query(&[("token", token(&account)), ("clientPlatform", "2".into())])
                .json(&json!({"projectId": project_id}));
            let raw = data(http::json(request).await?, &platform)?;
            for screen in array(&raw, "showListVO")? {
                let id = string(&screen["showId"]);
                if !valid_id(&id) {
                    continue;
                }
                let details = maoyan_tickets(&client, &account, &project_id, &id).await?;
                let tickets = maoyan_tiers(&details)?;
                screens.push(
                    json!({"id": id, "name": name(screen, &["showName"], &id), "tickets": tickets}),
                );
            }
            raw
        }
        "fenwandao" => {
            let raw = fenwandao_performs(&client, &account, &project_id).await?;
            for screen in fenwandao_screens(&raw)? {
                let id = string(&screen["id"]);
                if !valid_id(&id) {
                    continue;
                }
                let tickets: Vec<_> = array(screen, "seatPlans")?
                    .iter()
                    .filter(|item| valid_id(&string(&item["seatPlanId"])))
                    .map(|item| {
                        ticket(
                            &item["seatPlanId"],
                            name(item, &["seatPlanName"], &string(&item["seatPlanId"])),
                            first(item, &["seatPlanPrice", "price", "originalPrice"]),
                            fenwandao_state(item, None),
                        )
                    })
                    .collect();
                screens.push(
                    json!({"id": id, "name": name(screen, &["name"], &id), "tickets": tickets}),
                );
            }
            raw
        }
        "piaoxingqiu" => {
            let static_path = pxq_path(&project_id, "sessions_static_data");
            let dynamic_path = pxq_path(&project_id, "sessions_dynamic_data");
            let (raw, sessions) = tokio::try_join!(
                get(&client, &platform, &account, &static_path),
                get(&client, &platform, &account, &dynamic_path),
            )?;
            let sessions = array(&sessions, "sessionVOs")?;
            for screen in array(&raw, "sessionVOs")? {
                let id = string(&screen["bizShowSessionId"]);
                if !valid_id(&id) {
                    continue;
                }
                let inventory = pxq_inventory(&client, &account, &project_id, &id).await?;
                let session = sessions
                    .iter()
                    .find(|item| string(&item["bizShowSessionId"]) == id);
                let tickets = pxq_tickets(&inventory, session)?;
                screens.push(json!({"id": id, "name": name(screen, &["sessionName"], &id), "tickets": tickets}));
            }
            raw
        }
        _ => return Err("不支持的监控平台".into()),
    };
    if screens.is_empty()
        || screens
            .iter()
            .all(|screen| screen["tickets"].as_array().is_none_or(Vec::is_empty))
    {
        return Err("该活动暂未公布场次或票档，请稍后重试".into());
    }
    Ok(normalized_project(&platform, &project_id, &raw, screens))
}

pub(crate) async fn availability(
    platform: &str,
    account: &Value,
    project_id: &str,
    screen_id: &str,
    sku_id: &str,
) -> Result<StockState, String> {
    let client = client(platform, account)?;
    match platform {
        "maoyan" => {
            let raw = maoyan_tickets(&client, account, project_id, screen_id).await?;
            Ok(array(&raw, "ticketsVO")?
                .iter()
                .find(|item| string(&item["ticketId"]) == sku_id)
                .map(maoyan_state)
                .unwrap_or(StockState::Unknown))
        }
        "fenwandao" => {
            let request = request(
                &client,
                platform,
                account,
                "/performance/app/project/countDown",
            )?
            .query(&[("projectId", project_id)]);
            let countdown = countdown(&data(http::json(request).await?, platform)?);
            if countdown.is_some_and(|value| value > 0) {
                return Ok(StockState::Unavailable);
            }
            let raw = fenwandao_performs(&client, account, project_id).await?;
            fenwandao_availability(&raw, screen_id, sku_id, countdown)
        }
        "piaoxingqiu" => {
            let sessions = get(
                &client,
                platform,
                account,
                &pxq_path(project_id, "sessions_dynamic_data"),
            )
            .await?;
            let Some(session) = array(&sessions, "sessionVOs")?
                .iter()
                .find(|item| string(&item["bizShowSessionId"]) == screen_id)
            else {
                return Ok(StockState::Unknown);
            };
            if countdown(&session["sessionSaleTimeCountdown"]).is_some_and(|value| value > 0) {
                return Ok(StockState::Unavailable);
            }
            let raw = pxq_inventory(&client, account, project_id, screen_id).await?;
            pxq_availability(&raw, session, sku_id)
        }
        _ => Err("不支持的监控平台".into()),
    }
}

fn fenwandao_availability(
    raw: &Value,
    screen_id: &str,
    sku_id: &str,
    countdown: Option<i64>,
) -> Result<StockState, String> {
    let Some(screen) = fenwandao_screens(raw)?
        .into_iter()
        .find(|item| string(&item["id"]) == screen_id)
    else {
        return Ok(StockState::Unknown);
    };
    if blocked(screen) {
        return Ok(StockState::Unavailable);
    }
    Ok(array(screen, "seatPlans")?
        .iter()
        .find(|item| string(&item["seatPlanId"]) == sku_id)
        .map(|item| fenwandao_state(item, countdown))
        .unwrap_or(StockState::Unknown))
}

fn pxq_availability(raw: &Value, session: &Value, sku_id: &str) -> Result<StockState, String> {
    Ok(array(raw, "seatPlans")?
        .iter()
        .find(|item| string(&item["seatPlanId"]) == sku_id)
        .map(|item| pxq_state(item, session))
        .unwrap_or(StockState::Unknown))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_keep_platform_credentials_in_the_correct_place() {
        let account = json!({"cookie":"", "token":"Bearer sample-user-token"});
        let network = Client::new();
        let my = request(&network, "maoyan", &account, "/my/odea/show/tickets")
            .unwrap()
            .build()
            .unwrap();
        assert!(my
            .url()
            .query_pairs()
            .any(|(key, value)| key == "token" && value == "sample-user-token"));
        assert_eq!(my.headers()["X-Channel-ID"], "70001");
        assert!(!my.headers().contains_key(header::AUTHORIZATION));
        let fwd = request(
            &network,
            "fenwandao",
            &account,
            "/performance/app/project/get_performs",
        )
        .unwrap()
        .build()
        .unwrap();
        assert_eq!(
            fwd.headers()[header::AUTHORIZATION],
            "Bearer sample-user-token"
        );
        assert!(fwd.url().query().is_none());
        let pxq = request(
            &network,
            "piaoxingqiu",
            &json!({}),
            &pxq_path("show-id", "sessions_static_data"),
        )
        .unwrap()
        .build()
        .unwrap();
        assert_eq!(
            pxq.url().path(),
            "/cyy_gatewayapi/show/pub/v3/show/show-id/sessions_static_data"
        );
        assert!(!pxq.headers().contains_key(header::AUTHORIZATION));
        assert_eq!(pxq.headers()["terminal-src"], "WEIXIN_MINI");
    }

    #[test]
    fn platform_ids_allow_opaque_ids_but_cannot_escape_urls() {
        for id in ["123", "672efccc4d29730001cc4312", "show_12-AB"] {
            assert!(valid_id(id));
        }
        for id in ["", "0", "../123", "a?token=other", "x/y", "活动", "a#b"] {
            assert!(!valid_id(id));
        }
    }

    #[test]
    fn api_errors_never_become_stock_and_do_not_expose_upstream_messages() {
        for platform in ["maoyan", "fenwandao", "piaoxingqiu"] {
            let error = data(
                json!({"code":401,"statusCode":401,"data":{},"message":"private-token"}),
                platform,
            )
            .unwrap_err();
            assert!(!error.contains("private-token"));
        }
        assert!(data(json!({"code":10000,"data":0}), "fenwandao").is_ok());
        assert!(data(json!({"statusCode":200,"data":{}}), "piaoxingqiu").is_ok());
        assert!(data(json!({"code":0,"success":false,"data":{}}), "maoyan").is_err());
    }

    #[test]
    fn explicitly_unsuccessful_envelopes_cannot_supply_stock_even_with_success_codes() {
        for (platform, code) in [("maoyan", 0), ("fenwandao", 10000), ("piaoxingqiu", 200)] {
            for flag in [
                json!(false),
                json!("false"),
                json!(" FALSE "),
                json!(0),
                json!("0"),
            ] {
                let raw = json!({
                    "code":code, "success":flag, "message":"private-token",
                    "data":{"ticketsVO":[{"ticketId":"selected","remainingStock":2}]},
                });
                let error = data(raw, platform).unwrap_err();
                assert!(!error.contains("private-token"));
            }
            for flag in [
                json!(true),
                json!("true"),
                json!(1),
                json!("1"),
                Value::Null,
            ] {
                assert!(data(json!({"code":code,"success":flag,"data":{}}), platform).is_ok());
            }
        }
    }

    #[test]
    fn maoyan_requires_explicit_remaining_stock() {
        for item in [
            json!({}),
            json!({"remainingStock":-1}),
            json!({"limitQuantity":6}),
            json!({"remainingStock":"yes"}),
        ] {
            assert_eq!(maoyan_state(&item), StockState::Unknown);
        }
        assert_eq!(
            maoyan_state(&json!({"remainingStock":true})),
            StockState::Available
        );
        assert_eq!(
            maoyan_state(&json!({"remainingStock":"2"})),
            StockState::Available
        );
        assert_eq!(
            maoyan_state(&json!({"remainingStock":false})),
            StockState::Unavailable
        );
        assert_eq!(
            maoyan_state(&json!({"remainingStock":0})),
            StockState::Unavailable
        );
        assert_eq!(
            maoyan_state(&json!({"remainingStock":2,"statusText":"未开售"})),
            StockState::Unavailable
        );
        for flag in [json!(false), json!("false"), json!("0"), json!(0)] {
            assert_eq!(
                maoyan_state(&json!({"remainingStock":2,"canBuy":true,"enabled":flag})),
                StockState::Unavailable
            );
        }
    }

    #[test]
    fn maoyan_preserves_tier_labels_and_checks_sale_status_before_stock() {
        let ticket_list = json!({"ticketsVO":[
            {"ticketId":1,"description":"内场","ticketPriceVO":{"sellPrice":"580"},"remainingStock":1,"showStatus":"2"},
            {"ticketId":2,"remainingStock":5,"showStatus":1}
        ]});
        let tiers = maoyan_tiers(&ticket_list).unwrap();
        assert_eq!(
            tiers[0],
            json!({"id":"1","name":"内场","price":58000,"status":"可购"})
        );
        assert_eq!(tiers[1]["name"], "2");
        assert_ne!(tiers[1]["status"], "可购");
    }

    #[test]
    fn fenwandao_honors_registration_tags_even_for_displayed_tiers() {
        assert_eq!(
            fenwandao_state(&json!({"display":1}), Some(0)),
            StockState::Available
        );
        assert_eq!(
            fenwandao_state(&json!({"display":1,"stock":1}), Some(0)),
            StockState::Available
        );
        assert_eq!(
            fenwandao_state(
                &json!({"display":1,"stock":1,"tags":[{"tag":"缺票登记"}]}),
                Some(0)
            ),
            StockState::Unavailable
        );
    }

    #[test]
    fn every_unavailable_status_overrides_positive_stock_and_other_status_labels() {
        for label in ["已取消", "不可售", "不可购", "未开始", "无货", "缺货登记"]
        {
            for field in ["statusText", "saleStatusText", "buttonText", "buyBtnText"] {
                let mut ticket = json!({
                    "remainingStock":2, "stock":2, "display":1, "canBuyCount":2,
                    "statusText":"售票中",
                });
                ticket[field] = json!(label);
                assert_eq!(maoyan_state(&ticket), StockState::Unavailable);
                assert_eq!(fenwandao_state(&ticket, Some(0)), StockState::Unavailable);
                assert_eq!(
                    pxq_state(&ticket, &json!({"sessionSaleTimeCountdown":0})),
                    StockState::Unavailable
                );
                let mut session = json!({"sessionSaleTimeCountdown":0,"statusText":"售票中"});
                session[field] = json!(label);
                assert_eq!(
                    pxq_state(&json!({"canBuyCount":2}), &session),
                    StockState::Unavailable
                );
            }
        }
    }

    #[test]
    fn fenwandao_matches_selected_screen_and_tier_in_every_group_entry() {
        let raw = json!({"performInfos":[{"performInfo":[
            {"id":"s1","seatPlans":[{"seatPlanId":"t1","display":1}]},
            {"id":"s2","seatPlans":[{"seatPlanId":"t1","display":0},{"seatPlanId":"t2","display":1}]}
        ]}]});
        assert_eq!(
            fenwandao_availability(&raw, "s2", "t1", Some(0)).unwrap(),
            StockState::Unavailable
        );
        assert_eq!(
            fenwandao_availability(&raw, "s2", "t2", Some(0)).unwrap(),
            StockState::Available
        );
        assert_eq!(
            fenwandao_availability(&raw, "s2", "t2", Some(10)).unwrap(),
            StockState::Unavailable
        );
        assert_eq!(
            fenwandao_availability(&raw, "s2", "t2", None).unwrap(),
            StockState::Unknown
        );
        assert_eq!(
            fenwandao_availability(&raw, "s3", "t1", Some(0)).unwrap(),
            StockState::Unknown
        );
        assert_eq!(
            fenwandao_availability(&raw, "s1", "missing", Some(0)).unwrap(),
            StockState::Unknown
        );
        assert_eq!(
            fenwandao_state(&json!({"display":1,"stock":0}), Some(0)),
            StockState::Unavailable
        );
    }

    #[test]
    fn piaoxingqiu_uses_the_selected_sessions_countdown_and_tier() {
        let raw = json!({"seatPlans":[{"seatPlanId":"a","canBuyCount":0},{"seatPlanId":"b","canBuyCount":2}]});
        let session = json!({"sessionSaleTimeCountdown":0});
        assert_eq!(
            pxq_availability(&raw, &session, "a").unwrap(),
            StockState::Unavailable
        );
        assert_eq!(
            pxq_availability(&raw, &session, "b").unwrap(),
            StockState::Available
        );
        assert_eq!(
            pxq_availability(&raw, &json!({"sessionSaleTimeCountdown":-1}), "b").unwrap(),
            StockState::Available
        );
        assert_eq!(
            pxq_availability(&raw, &session, "missing").unwrap(),
            StockState::Unknown
        );
        assert_eq!(
            pxq_availability(&raw, &json!({"sessionSaleTimeCountdown":100}), "b").unwrap(),
            StockState::Unavailable
        );
        assert_eq!(
            pxq_availability(&raw, &json!({}), "b").unwrap(),
            StockState::Unknown
        );
        assert_eq!(
            pxq_state(&json!({"limitBuyCount":6}), &session),
            StockState::Unknown
        );
    }

    #[test]
    fn piaoxingqiu_display_joins_live_inventory_by_tier_id_and_matches_monitoring() {
        let details = json!({"seatPlans":[
            {"seatPlanId":"sold-out","seatPlanName":"看台","originalPrice":"188","canBuyCount":9},
            {"seatPlanId":"available","seatPlanName":"内场","originalPrice":"388"},
            {"seatPlanId":"missing","seatPlanName":"尚无库存数据","originalPrice":"588"}
        ]});
        let inventory = json!({"seatPlans":[
            {"seatPlanId":"available","canBuyCount":"2"},
            {"seatPlanId":"unrelated","canBuyCount":100},
            {"seatPlanId":"sold-out","canBuyCount":0}
        ]});
        let session = json!({"sessionSaleTimeCountdown":-1});
        let merged = pxq_merge_inventory(&details, &inventory).unwrap();
        let tickets = pxq_tickets(&merged, Some(&session)).unwrap();
        assert_eq!(tickets.len(), 3);
        assert_eq!(tickets[0]["id"], "sold-out");
        assert_eq!(tickets[0]["name"], "看台");
        assert_eq!(tickets[0]["price"], 18800);
        assert_eq!(tickets[0]["status"], "暂无可购余票");
        assert_eq!(tickets[1]["status"], "有票");
        assert_eq!(tickets[2]["status"], "状态未知");
        for (index, state) in [
            StockState::Unavailable,
            StockState::Available,
            StockState::Unknown,
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(
                pxq_availability(&merged, &session, &string(&tickets[index]["id"])).unwrap(),
                *state
            );
        }
    }

    #[test]
    fn piaoxingqiu_display_respects_sale_time_and_missing_dynamic_data() {
        let details = json!({"seatPlans":[{"seatPlanId":"tier","originalPrice":188}]});
        let inventory = json!({"seatPlans":[{"seatPlanId":"tier","canBuyCount":2}]});
        let merged = pxq_merge_inventory(&details, &inventory).unwrap();
        let future = json!({"sessionSaleTimeCountdown":60});
        assert_eq!(
            pxq_tickets(&merged, Some(&future)).unwrap()[0]["status"],
            "未开售"
        );
        assert_eq!(pxq_tickets(&merged, None).unwrap()[0]["status"], "状态未知");
        let missing_stock = json!({"seatPlans":[{"seatPlanId":"tier","limitBuyCount":6}]});
        let missing_stock = pxq_merge_inventory(&details, &missing_stock).unwrap();
        let started = json!({"sessionSaleTimeCountdown":0});
        assert_eq!(
            pxq_tickets(&missing_stock, Some(&started)).unwrap()[0]["status"],
            "状态未知"
        );
        assert!(pxq_merge_inventory(&details, &json!({})).is_err());
        assert!(pxq_tickets(&json!({}), Some(&started)).is_err());
    }

    fn assert_pxq_display_and_monitor(
        merged: &Value,
        session: &Value,
        expected: StockState,
        label: &str,
    ) {
        let tickets = pxq_tickets(merged, Some(session)).unwrap();
        assert_eq!(tickets.len(), 1);
        assert_eq!(tickets[0]["id"], "tier");
        assert_eq!(tickets[0]["status"], label);
        assert_eq!(pxq_availability(merged, session, "tier").unwrap(), expected);
    }

    #[test]
    fn piaoxingqiu_live_session_status_handles_stock_without_a_countdown() {
        let details = json!({"seatPlans":[{
            "seatPlanId":"tier", "seatPlanName":"看台", "originalPrice":188,
            "saleStarted":true, "isStopSale":false, "channelHideFlag":false,
        }]});
        for status in ["ON_SALE", "PRE_SALE"] {
            let session = json!({
                "sessionStatus":status, "allSeatPlansNotBeginSale":false,
                "hasSessionSoldOut":false,
            });
            let inventory = json!({"seatPlans":[{
                "seatPlanId":"tier", "canBuyCount":999999,
                "saleStarted":true, "channelHideFlag":false,
            }]});
            let merged = pxq_merge_inventory(&details, &inventory).unwrap();
            assert_pxq_display_and_monitor(&merged, &session, StockState::Available, "有票");
            let displayed = pxq_tickets(&merged, Some(&session)).unwrap();
            assert!(!serde_json::to_string(&displayed)
                .unwrap()
                .contains("999999"));
            assert!(displayed[0].get("canBuyCount").is_none());

            let sold_out = json!({"seatPlans":[{"seatPlanId":"tier","canBuyCount":0}]});
            let merged = pxq_merge_inventory(&details, &sold_out).unwrap();
            assert_pxq_display_and_monitor(
                &merged,
                &session,
                StockState::Unavailable,
                "暂无可购余票",
            );
        }
    }

    #[test]
    fn piaoxingqiu_sale_restrictions_override_positive_dynamic_stock() {
        let details = json!({"seatPlans":[{
            "seatPlanId":"tier", "originalPrice":188, "saleStarted":true,
        }]});
        let inventory = json!({"seatPlans":[{"seatPlanId":"tier","canBuyCount":999999}]});
        let merged = pxq_merge_inventory(&details, &inventory).unwrap();
        for (session, label) in [
            (json!({"sessionStatus":"PENDING"}), "未开售"),
            (
                json!({"sessionStatus":"ON_SALE","sessionSaleTimeCountdown":60}),
                "未开售",
            ),
            (
                json!({"sessionStatus":"PRE_SALE","allSeatPlansNotBeginSale":true}),
                "未开售",
            ),
            (json!({"sessionStatus":"DISABLED"}), "停售"),
            (json!({"sessionStatus":"CANCELED"}), "已取消"),
            (json!({"sessionStatus":"DELAY"}), "延期"),
            (
                json!({"sessionStatus":"ON_SALE","hasSessionSoldOut":true}),
                "暂无可购余票",
            ),
            (json!({"sessionStatus":"SOLD_OUT"}), "暂无可购余票"),
            (json!({"sessionStatus":"LACK_OF_TICKET"}), "暂无可购余票"),
        ] {
            assert_pxq_display_and_monitor(&merged, &session, StockState::Unavailable, label);
        }
        let session = json!({"sessionStatus":"ON_SALE"});
        for (field, value, label) in [
            ("saleStarted", json!(false), "未开售"),
            ("isStopSale", json!(true), "暂不可购"),
            ("channelHideFlag", json!(true), "暂不可购"),
        ] {
            let mut restricted = inventory.clone();
            restricted["seatPlans"][0][field] = value;
            let merged = pxq_merge_inventory(&details, &restricted).unwrap();
            assert_pxq_display_and_monitor(&merged, &session, StockState::Unavailable, label);
        }
    }

    #[test]
    fn piaoxingqiu_merges_static_sale_restrictions_and_latest_dynamic_overrides() {
        let session = json!({"sessionStatus":"ON_SALE"});
        for (static_stop, dynamic_stop, state, label) in [
            (true, None, StockState::Unavailable, "暂不可购"),
            (false, Some(true), StockState::Unavailable, "暂不可购"),
            (true, Some(false), StockState::Available, "有票"),
        ] {
            let details = json!({"seatPlans":[{
                "seatPlanId":"tier", "originalPrice":188, "isStopSale":static_stop,
            }]});
            let mut inventory = json!({"seatPlans":[{"seatPlanId":"tier","canBuyCount":999999}]});
            if let Some(stop) = dynamic_stop {
                inventory["seatPlans"][0]["isStopSale"] = json!(stop);
            }
            let merged = pxq_merge_inventory(&details, &inventory).unwrap();
            assert_pxq_display_and_monitor(&merged, &session, state, label);
        }
    }

    #[test]
    fn missing_dynamic_restrictions_do_not_clear_a_stopped_tier() {
        let details = json!({"seatPlans":[{"seatPlanId":"tier","isStopSale":true}]});
        let inventory =
            json!({"seatPlans":[{"seatPlanId":"tier","canBuyCount":3,"isStopSale":null}]});
        let merged = pxq_merge_inventory(&details, &inventory).unwrap();
        assert_pxq_display_and_monitor(
            &merged,
            &json!({"sessionStatus":"ON_SALE"}),
            StockState::Unavailable,
            "暂不可购",
        );
    }

    #[test]
    fn piaoxingqiu_never_uses_static_counts_waitlists_or_limits_as_current_stock() {
        let details = json!({"seatPlans":[{
            "seatPlanId":"tier", "originalPrice":188, "canBuyCount":999999,
            "waitListCanBuyCount":999999, "limitation":6,
        }]});
        let session = json!({"sessionStatus":"ON_SALE"});
        for inventory in [
            json!({"seatPlans":[]}),
            json!({"seatPlans":[{"seatPlanId":"different-tier","canBuyCount":999999}]}),
            json!({"seatPlans":[{"seatPlanId":"tier","waitListCanBuyCount":999999,"limitation":6,"limitBuyCount":6}]}),
        ] {
            let merged = pxq_merge_inventory(&details, &inventory).unwrap();
            assert!(merged["seatPlans"][0].get("canBuyCount").is_none());
            assert_pxq_display_and_monitor(&merged, &session, StockState::Unknown, "状态未知");
        }
        let inventory = json!({"seatPlans":[{
            "seatPlanId":"tier", "canBuyCount":0, "waitListCanBuyCount":999999,
        }]});
        let merged = pxq_merge_inventory(&details, &inventory).unwrap();
        assert_pxq_display_and_monitor(&merged, &session, StockState::Unavailable, "暂无可购余票");
    }

    #[test]
    fn piaoxingqiu_preserves_unknown_session_states_even_with_positive_stock() {
        let details = json!({"seatPlans":[{"seatPlanId":"tier","originalPrice":188}]});
        let inventory = json!({"seatPlans":[{"seatPlanId":"tier","canBuyCount":999999}]});
        let merged = pxq_merge_inventory(&details, &inventory).unwrap();
        for session in [
            json!({}),
            json!({"sessionStatus":"UNKNOWN"}),
            json!({"sessionStatus":"NEW_API_STATE","sessionSaleTimeCountdown":0}),
        ] {
            assert_pxq_display_and_monitor(&merged, &session, StockState::Unknown, "状态未知");
        }
        assert_eq!(pxq_tickets(&merged, None).unwrap()[0]["status"], "状态未知");
    }

    #[test]
    fn sold_out_tiers_are_preserved_and_prices_are_in_cents() {
        let tickets = vec![ticket(
            &json!("sold-out"),
            "看台".into(),
            &json!("299.50"),
            StockState::Unavailable,
        )];
        let project = normalized_project(
            "piaoxingqiu",
            "event",
            &json!({}),
            vec![json!({"id":"screen","name":"场次","tickets":tickets})],
        );
        assert_eq!(project["screens"][0]["tickets"][0]["id"], "sold-out");
        assert_eq!(project["screens"][0]["tickets"][0]["price"], 29950);
        assert_eq!(
            project["screens"][0]["tickets"][0]["status"],
            "暂无可购余票"
        );
        assert_eq!(cents(&json!(-1)), None);
        assert_eq!(cents(&Value::Null), None);
        assert_eq!(cents(&json!(0)), Some(0));
    }
}
