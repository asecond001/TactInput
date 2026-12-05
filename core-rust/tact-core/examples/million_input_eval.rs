//! High-throughput offline 1,000,000+ keystroke evaluation & failure-clustering harness
//! for `PinyinEngineV2`. Pure offline (`std` + `tact_core` only).
//!
//! Run with:
//! `cargo run --release --manifest-path core-rust/tact-core/Cargo.toml --example million_input_eval`

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use tact_core::ime::compiler::{parse_bigram_tsv, parse_plain_txt, BinaryDictV2Builder};
use tact_core::ime::config::{FuzzyPinyinConfig, ImeConfig};
use tact_core::ime::dict_v2::{DictLayerKind, LayeredDictionary, MmapDictV2};
use tact_core::ime::user_dict::UserDictStore;
use tact_core::ime::{InputEngine, KeyCode, KeyEvent, PinyinEngineV2};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn load_dict() -> Arc<LayeredDictionary> {
    let root = repo_root();
    let zh_path = root.join("assets").join("dicts").join("base_zh.tactdict");
    let en_path = root.join("assets").join("dicts").join("base_en.tactdict");
    if zh_path.is_file() && en_path.is_file() {
        let zh = MmapDictV2::open(&zh_path).expect("open base_zh.tactdict");
        let en = MmapDictV2::open(&en_path).expect("open base_en.tactdict");
        return Arc::new(LayeredDictionary::from_layers(
            Some(zh),
            Some(en),
            Vec::new(),
        ));
    }

    let zh_txt = fs::read_to_string(root.join("assets/dicts/curated_zh.txt")).unwrap();
    let nouns_txt =
        fs::read_to_string(root.join("assets/dicts/curated_nouns.txt")).unwrap_or_default();
    let en_txt = fs::read_to_string(root.join("assets/dicts/curated_en.txt")).unwrap();
    let bg_tsv = fs::read_to_string(root.join("assets/dicts/curated_bigrams.tsv")).unwrap();

    let mut zb = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
    if !nouns_txt.is_empty() {
        zb.add_entries(parse_plain_txt(&nouns_txt, None, false).unwrap());
    }
    zb.add_entries(parse_plain_txt(&zh_txt, None, false).unwrap());
    zb.add_bigrams(parse_bigram_tsv(&bg_tsv).unwrap());
    let zh = MmapDictV2::from_bytes(Arc::from(zb.build().unwrap())).unwrap();

    let mut eb = BinaryDictV2Builder::new(DictLayerKind::BaseEn, 0);
    eb.add_entries(parse_plain_txt(&en_txt, None, true).unwrap());
    let en = MmapDictV2::from_bytes(Arc::from(eb.build().unwrap())).unwrap();

    Arc::new(LayeredDictionary::from_layers(
        Some(zh),
        Some(en),
        Vec::new(),
    ))
}

#[derive(Clone)]
struct WordEvalItem {
    code: String,
    expected: String,
    weight: u32,
}

fn load_corpus_items(max_items: usize) -> Vec<WordEvalItem> {
    let root = repo_root();
    let merged = root.join("target/dict-sources/merged_zh.txt");
    let src_path = if merged.is_file() {
        merged
    } else {
        root.join("assets/dicts/curated_zh.txt")
    };
    let raw = fs::read_to_string(&src_path).expect("read lexicon source");
    // Deduplicate by best code->expected with highest corpus weight so homophones do not clash artificially,
    // and pick the highest-frequency canonical word for each exact pinyin code when evaluating Top-1.
    let mut best_by_code: HashMap<String, (String, u32)> = HashMap::with_capacity(200_000);
    for line in raw.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        let mut parts = s.split('\t');
        let Some(text) = parts.next() else { continue };
        let Some(syls) = parts.next() else { continue };
        let w: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(100);
        let text_len = text.chars().count();
        if !(1..=4).contains(&text_len) || w < 120 {
            continue;
        }
        let code: String = syls.chars().filter(|c| c.is_ascii_alphabetic()).collect();
        if code.is_empty() || code.len() > 16 {
            continue;
        }
        best_by_code
            .entry(code)
            .and_modify(|e| {
                if w > e.1 {
                    *e = (text.to_string(), w);
                }
            })
            .or_insert_with(|| (text.to_string(), w));
    }

    let mut items: Vec<WordEvalItem> = best_by_code
        .into_iter()
        .map(|(code, (expected, weight))| WordEvalItem {
            code,
            expected,
            weight,
        })
        .collect();
    items.sort_by(|a, b| b.weight.cmp(&a.weight).then_with(|| a.code.cmp(&b.code)));
    items.truncate(max_items);
    items
}

fn single_letter_priors() -> &'static [(&'static str, &'static str)] {
    &[
        ("a", "啊"),
        ("b", "不"),
        ("c", "从"),
        ("d", "的"),
        ("e", "饿"),
        ("f", "发"),
        ("g", "个"),
        ("h", "和"),
        ("j", "就"),
        ("k", "可"),
        ("l", "了"),
        ("m", "没"),
        ("n", "你"),
        ("o", "哦"),
        ("p", "平"),
        ("q", "去"),
        ("r", "人"),
        ("s", "是"),
        ("t", "他"),
        ("w", "我"),
        ("x", "想"),
        ("y", "一"),
        ("z", "在"),
    ]
}

fn build_poisoned_user_dict(now_ms: u64) -> UserDictStore {
    let mut ud = UserDictStore::new();
    let poison = [
        ("diedai", "die dai", "迭代", 25u32),
        ("dierhang", "di er hang", "第二行", 18),
        ("diyi", "di yi", "第一", 30),
        ("dajia", "da jia", "大家", 40),
        ("dongxi", "dong xi", "东西", 22),
        ("shuru", "shu ru", "输入", 35),
        ("shurufa", "shu ru fa", "输入法", 28),
        ("suiran", "sui ran", "虽然", 15),
        ("suoyi", "suo yi", "所以", 26),
        ("shouji", "shou ji", "手机", 20),
        ("women", "wo men", "我们", 45),
        ("wenti", "wen ti", "问题", 32),
        ("weishenme", "wei shen me", "为什么", 20),
        ("bushi", "bu shi", "不是", 35),
        ("banfa", "ban fa", "办法", 18),
        ("zhidao", "zhi dao", "知道", 30),
        ("zhege", "zhe ge", "这个", 38),
        ("ziji", "zi ji", "自己", 28),
        ("nimen", "ni men", "你们", 22),
        ("tamen", "ta men", "他们", 24),
        ("jintian", "jin tian", "今天", 25),
        ("xianzai", "xian zai", "现在", 30),
        ("keyi", "ke yi", "可以", 34),
        ("meiyou", "mei you", "没有", 36),
        ("haode", "hao de", "好的", 28),
        ("yijing", "yi jing", "已经", 24),
        ("chengxu", "cheng xu", "程序", 18),
        ("fangan", "fang an", "方案", 16),
        ("gengxin", "geng xin", "更新", 22),
        ("loupan", "lou pan", "楼盘", 12),
        ("peizhi", "pei zhi", "配置", 19),
        ("queren", "que ren", "确认", 21),
        ("ruanjian", "ruan jian", "软件", 23),
        ("ankuang", "an kuang", "安康", 10),
        ("ciku", "ci ku", "词库", 17),
        ("erqie", "er qie", "而且", 19),
        ("oudi", "ou di", "欧迪", 10),
    ];
    for (idx, (code, syls, text, hits)) in poison.iter().enumerate() {
        for _ in 0..*hits {
            ud.record_commit(
                code,
                syls,
                text,
                false,
                now_ms - (idx as u64) * 1000,
                "eval",
            );
        }
    }
    ud
}

fn core_sentence_cases() -> Vec<(&'static str, &'static str)> {
    vec![
        // Daily conversation & greetings
        ("jintiantianqibucuo", "今天天气不错"),
        ("womenyiqiquchifanba", "我们一起去吃饭吧"),
        ("xianzaiyijingwanshangshidianle", "现在已经晚上十点了"),
        ("xiexienidebangmang", "谢谢你的帮忙"),
        ("womingtianshangwuqugongsi", "我明天上午去公司"),
        ("duibuqiwogangcaimeikanjian", "对不起我刚才没看见"),
        ("nengbunengbangwokanxia", "能不能帮我看下"),
        ("dajiahaohuanyingshiyong", "大家好欢迎使用"),
        ("shibushiyouyidiancuowu", "是不是有一点错误"),
        ("ruguoyouwentikeyiwenwo", "如果有问题可以问我"),
        ("woshuodehuayoudaoli", "我说的话有道理"),
        ("tamenjuecezhengque", "他们决策正确"),
        ("lianggerenzaiyiqitaolun", "两个人在一起讨论"),
        ("zaoshanghaojintianyoudianleng", "早上好今天有点冷"),
        ("wanshanghuijiazhuyianquan", "晚上回家注意安全"),
        ("mingtianjianbiechidaole", "明天见别迟到了"),
        ("nizaiganshenmene", "你在干什么呢"),
        ("woxianzaihenmangyihuierliao", "我现在很忙一会儿聊"),
        ("meiguanxiwomenmanmanlai", "没关系我们慢慢来"),
        ("feichangganxienidezhichi", "非常感谢你的支持"),
        ("zheshiwodiyicilai", "这是我第一次来"),
        ("tingqilaizhenbucuo", "听起来真不错"),
        ("qishizhejianshihenjiandan", "其实这件事很简单"),
        ("shijianshizuihaodezhengming", "时间是最好的证明"),
        ("buxuyaodanxinzhegewenti", "不需要担心这个问题"),
        ("womenyinggaigengjianuli", "我们应该更加努力"),
        ("qingwennengbunengzaishuoyibian", "请问能不能再说一遍"),
        ("zhunbeihaolejiukeyichufa", "准备好了就可以出发"),
        ("jintiankaixindebudeliao", "今天开心的不得了"),
        ("xiwangyiqieshunli", "希望一切顺利"),
        // Tech, AI, Software & TactInput scenarios
        ("qingdakaishezhijiemian", "请打开设置界面"),
        ("zheshiyigefeichanghaodefangan", "这是一个非常好的方案"),
        ("shurufazhengzaizhichimohuyin", "输入法正在支持模糊音"),
        (
            "jiantiebantongbujingguoduandaoduanjiami",
            "剪贴板同步经过端到端加密",
        ),
        ("mingtianshangwuwomenkaishiceshi", "明天上午我们开始测试"),
        (
            "buxuyaolianwangyenengliuchangshuru",
            "不需要联网也能流畅输入",
        ),
        ("jintianwanshanganpaixiangmu", "今天晚上安排项目"),
        (
            "diannaoxingnenghaiyouyouhuakongjian",
            "电脑性能还有优化空间",
        ),
        ("dianjiquerenbaocunpeizhi", "点击确认保存配置"),
        ("qingjianchashujukuhewangluo", "请检查数据库和网络"),
        ("womendejiagoushejihenwending", "我们的架构设计很稳定"),
        ("shishizhengmingzhegefanganhenhao", "事实证明这个方案很好"),
        ("wozuijinzaiyanjiukaiyuanxiangmu", "我最近在研究开源项目"),
        ("kaifarenyuanxuyaojiaqiangceshi", "开发人员需要加强测试"),
        ("xitonggengxinzhihouxuyaochongqi", "系统更新之后需要重启"),
        ("rengongzhinengjishufazhanxunsu", "人工智能技术发展迅速"),
        ("damoxingtuilisuduyuelaiyuekuai", "大模型推理速度越来越快"),
        (
            "qingfuzhilianjiebingsaomiaoerweima",
            "请复制链接并扫描二维码",
        ),
        ("yunfuwuqizhengzaijinxingbushu", "云服务器正在进行部署"),
        ("daimayijingtijiaodaocangku", "代码已经提交到仓库"),
        ("xiugaiwanzhihoujishiceshi", "修改完之后及时测试"),
        ("qingshuruzhengquedemima", "请输入正确的密码"),
        (
            "juyuwangneitongbusudufeichangkuai",
            "局域网内同步速度非常快",
        ),
        ("zhegegongnengfeichangshiyong", "这个功能非常实用"),
        ("bencixingnengtishengmingxian", "本次性能提升明显"),
        ("neicunzhanyongyijingdadajiangdi", "内存占用已经大大降低"),
        ("yonghutiyanfeichangzhongyao", "用户体验非常重要"),
        ("qingtigonggengduoxijie", "请提供更多细节"),
        ("womenshezhilezidongbeifen", "我们设置了自动备份"),
        ("shujuyijingjiazaiwancheng", "数据已经加载完成"),
        // Dining, Shopping, Travel & Everyday Life
        ("chuanleliangjianmaoyi", "穿了两件毛衣"),
        ("jintianzhongwuchishenmehao", "今天中午吃什么好"),
        ("woxiangdianyibeikafei", "我想点一杯咖啡"),
        ("kuaididagaihaiyaoliangtian", "快递大概还要两天"),
        ("wozuotianmaileyitaijixiejianpan", "我昨天买了一台机械键盘"),
        ("gaotiezhanliwomengengjin", "高铁站离我们更近"),
        ("mingtianyaochuchaiqushanghai", "明天要出差去上海"),
        (
            "jintianxiawuyaoquchaoshimaishucai",
            "今天下午要去超市买蔬菜",
        ),
        ("wanshangxianghepengyouquchihuoguo", "晚上想和朋友去吃火锅"),
        ("qingbangwosaoerweimafukuan", "请帮我扫二维码付款"),
        ("zhejiafanguandeweidaozhenbucuo", "这家饭馆的味道真不错"),
        ("chumenshijidedaishangyusan", "出门时记得带上雨伞"),
        ("woshoujimeidianlexuyaochongdian", "我手机没电了需要充电"),
        ("ditiezaoshangtebieyongji", "地铁早上特别拥挤"),
        ("jintianwaimaibishangcideman", "今天外卖比上次的慢"),
        ("zhejianshiyijingjiejuele", "这件事已经解决了"),
        ("qingwenzuijindeyinhangzainali", "请问最近的银行在哪里"),
        ("zhegejiagefeichangheli", "这个价格非常合理"),
        ("jianyininzaizixikaolvyixia", "建议您再仔细考虑一下"),
        ("zhongguodiyidaqiangguo", "中国第一大强国"),
        ("shenzhenhebeijingdouhenhao", "深圳和北京都很好"),
        ("beijingdedongtianhenleng", "北京的冬天很冷"),
        ("hangzhoudexihufengjinghenmei", "杭州的西湖风景很美"),
        ("xihuanhekafeihaishinaicha", "喜欢喝咖啡还是奶茶"),
        ("nideyijianfeichangbaogui", "你的意见非常宝贵"),
        ("xiayibuwomenyaozuoshiyan", "下一步我们要做实验"),
        ("baogaojintianwanshangjiao", "报告今天晚上交"),
        ("womenduiweilaichongmanxinxin", "我们对未来充满信心"),
        ("yudingmingtianwanshangdefandian", "预订明天晚上的饭店"),
        ("taolunhuiyiyejieshule", "讨论会议也结束了"),
        ("qingbangwodayinyifenwenjian", "请帮我打印一份文件"),
        ("laobanxuyaokanyixiazhoubao", "老板需要看一下周报"),
        ("suoyourendouzairenzhengongzuo", "所有人都在认真工作"),
        ("xiwangxiagexingqinenggouwancheng", "希望下个星期能够完成"),
        ("zhegebanbenzhengshifabule", "这个版本正式发布了"),
        ("nidedianhuahaomashiduoshao", "你的电话号码是多少"),
        ("wobuxiaoxinshanchulewenjian", "我不小心删除了文件"),
        ("shenghuozhongchongmanlexiwang", "生活中充满了希望"),
        ("xiezuonenglihuimanmantigao", "写作能力会慢慢提高"),
        (
            "duoduxiehaoshuduizhishiyoubangzhu",
            "多读些好书对知识有帮助",
        ),
        ("womendejihuaanqituijin", "我们的计划按期推进"),
        ("yudaowentibuyaojizao", "遇到问题不要急躁"),
        ("baochinaixinhezhuanzhu", "保持耐心和专注"),
        ("ganxiegeweidepeibanyuzhichi", "感谢各位的陪伴与支持"),
        ("qingzaixiagejieduanjixuyouhua", "请在下个阶段继续优化"),
        // Round 31: +50 Harder Colloquial, Polyphonic, Long Multi-Clause & Engineering Sentences
        (
            "womendekehufankuishuojiemiantubiaoyouwentixuyaojinkuaitiaozheng",
            "我们的客户反馈说界面图标有问题需要尽快调整",
        ),
        (
            "jinnianxiatianqiwentebiegaodajiawaichuzhuyifangshai",
            "今年夏天气温特别高大家外出注意防晒",
        ),
        (
            "zuotianwanshangshuidehenwanyijingshidianduocaiqichuang",
            "昨天晚上睡得很晚已经十点多才起床",
        ),
        (
            "zhegeyinyuefeichanghaotingrangrenxinqingyukuai",
            "这个音乐非常好听让人心情愉快",
        ),
        (
            "tadaizheyigedaxinglixiangqujichangganfeiji",
            "他带着一个大行李箱去机场赶飞机",
        ),
        (
            "qingbangwochayixiagongsifujindeyinhangzainali",
            "请帮我查一下公司附近的银行在哪里",
        ),
        (
            "womenxuyaoduizhetaodaimajinxingyiciquanmianchonggou",
            "我们需要对这套代码进行一次全面重构",
        ),
        (
            "zhegeyouxidehuamianfeichangjingmeidanyoudianka",
            "这个游戏的画面非常精美但有点卡",
        ),
        (
            "womingtiandagailiudianzhongzuoyouhuidaojiali",
            "我明天大概六点钟左右回到家里",
        ),
        (
            "qingshurunindenichengheyouxiangdizhizuoweizhucexinxi",
            "请输入您的昵称和邮箱地址作为注册信息",
        ),
        (
            "zhejianshifashengdeyoudianturanrangrenmeixiangdao",
            "这件事发生得有点突然让人没想到",
        ),
        (
            "mingtianzhaojiafangyiqitaolunxiangmupaiqiheyanshoubiaozhun",
            "明天找甲方一起讨论项目排期和验收标准",
        ),
        (
            "zhecihuodongdecanjiarenshubiwomenshexiangdehaiyaoduo",
            "这次活动的参加人数比我们设想的还要多",
        ),
        (
            "woyijingbatongbujiaobenbushudaoyunfuwuqishangmianle",
            "我已经把同步脚本部署到云服务器上面了",
        ),
        (
            "shiyongshurufadeshihouyidingyaozhuyiyinsianquanbaohu",
            "使用输入法的时候一定要注意隐私安全保护",
        ),
        (
            "ruguowangluobuwendingkeyixianyongjuyuwangjianchayixia",
            "如果网络不稳定可以先用局域网检查一下",
        ),
        (
            "taweishenmejintianmeiyoulaiwomendeyanjiuhuiyi",
            "他为什么今天没有来我们的研究会议",
        ),
        (
            "qingninzaixitongshezhizhongkaiqimohuyinzhengtishibie",
            "请您在系统设置中开启模糊音整体识别",
        ),
        (
            "zhichidashujuliangdekuaisuchazhaoyijiciyutihuangongneng",
            "支持大数据量的快速查找以及词语替换功能",
        ),
        (
            "dianjishangfanganniujiukeyifuzhipeiduilianjiedaojiantieban",
            "点击上方按钮就可以复制配对链接到剪贴板",
        ),
        (
            "niyoukongdeshihoukanyixiazhegebanbendegengxinrizhi",
            "你有空的时候看一下这个版本的更新日志",
        ),
        (
            "zhegecangkuhaimeiyouhebingdaozhufenzhishangmianqu",
            "这个仓库还没有合并到主分支上面去",
        ),
        (
            "zuijinjiabangongzuobijiaomangyoushihouxuyaoshidangxiuxi",
            "最近加班工作比较忙有时候需要适当休息",
        ),
        (
            "womaileliangzhangzhoumoquhangzhoudegaotiechepiao",
            "我买了两张周末去杭州的高铁车票",
        ),
        (
            "mingtianzhongwuyaohepengyoumenyiqiquchishaokao",
            "明天中午要和朋友们一起去吃烧烤",
        ),
        (
            "jintianxiawuganjuehaiyoudianlengjidechuanshangmaoyi",
            "今天下午感觉还有点冷记得穿上毛衣",
        ),
        (
            "zheshiwomenjinnianfabudedisangezhongdaanquanbanben",
            "这是我们今年发布的第三个重大安全版本",
        ),
        (
            "xianzaidedamoxingkeyichulishifenfuzadepiliangrenwu",
            "现在的大模型可以处理十分复杂的批量任务",
        ),
        (
            "qingbaozhengmeigehexinhanshuyouyigewanzhengdedanyuanceshi",
            "请保证每个核心函数有一个完整的单元测试",
        ),
        (
            "womengengjiakanzhongyonghudedazitiyanhexiangyingsudu",
            "我们更加看重用户的打字体验和响应速度",
        ),
        (
            "zuotianshangxianzhihouzhengtixingnengtishenglebaifenzhisanshi",
            "昨天上线之后整体性能提升了百分之三十",
        ),
        (
            "ninzaizhelibiaojideminganciwoyidingbuhuibaocundaobendi",
            "您在这里标记的敏感词我一定不会保存到本地",
        ),
        (
            "jiantiebanlishijiluzaibendibaocunzhiqianquanbujiami",
            "剪贴板历史记录在本地保存之前全部加密",
        ),
        (
            "wozuotianwanshangshoudaolelaobanfalaidejinjitongzhi",
            "我昨天晚上收到了老板发来的紧急通知",
        ),
        (
            "xianzaizaixianrenshuhaizaibuduanzengjiaqingbaochizhuanzhu",
            "现在在线人数还在不断增加请保持专注",
        ),
        (
            "zhegeqixianhaizaiyanzhangdajiaxuyaolijiebingpeihe",
            "这个期限还在延长大家需要理解并配合",
        ),
        (
            "woxianggaichengliudianzhongdengnidaidajiaquchifan",
            "我想改成六点钟等你带大家去吃饭",
        ),
        (
            "zhegejiekoudechuanshusuduyuelaiyuekuaiyouhuaxiaoguohenhao",
            "这个接口的传输速度越来越快优化效果很好",
        ),
        (
            "nengbunenggeiwofayifenxiangxideanzhuangbuzhouheshuomingwendang",
            "能不能给我发一份详细的安装步骤和说明文档",
        ),
        (
            "tamenshuodefeichangyoudaolizhegeyijianzhidedajiacankao",
            "他们说得非常有道理这个意见值得大家参考",
        ),
        (
            "zhegegongnengshangxiandediyitianjiuhuodeleyonghudehaoping",
            "这个功能上线的第一天就获得了用户的好评",
        ),
        (
            "qingdakairuanjianshezhigouxuanxiamianzidonggengxinxuanxiang",
            "请打开软件设置勾选下面自动更新选项",
        ),
        (
            "zhejianshifanyingleyouhuajieguohexiangyingshijianzhizhongdexiaolv",
            "这件事反映了优化结果和响应时间之中的效率",
        ),
        (
            "womengongtongjiejueleduonianyilaiyizhimeiyoujiejuedewenti",
            "我们共同解决了多年以来一直没有解决的问题",
        ),
        (
            "ruhebaozhengduozhongshebeizhijiandeshiyongsuduyizhi",
            "如何保证多种设备之间的使用速度一致",
        ),
        (
            "jiekoudiaoyongshibaihouqingjishichakanhoutairizhiwenjian",
            "接口调用失败后请及时查看后台日志文件",
        ),
        (
            "mingtiandagaijiukeyiwanchengsuoyoukaifarenwubingfabu",
            "明天大概就可以完成所有开发任务并发布",
        ),
        (
            "zhegepeizhiwenjianshifouyunxuzidingyikuaijiejianshezhi",
            "这个配置文件是否允许自定义快捷键设置",
        ),
        (
            "niyongdejiantiebantongbufuwuyaohuanzhegeshezhifangan",
            "你用的剪贴板同步服务要换这个设置方案",
        ),
        (
            "womenyaojianchichangqizhuyisixiangxunxujianjinbuduanjinbu",
            "我们要坚持长期主义思想循序渐进不断进步",
        ),
    ]
}

fn run_single_letter_suite(
    dict: &Arc<LayeredDictionary>,
    poisoned: bool,
    evals: &mut u64,
    lat_us: &mut Vec<u32>,
) -> (usize, usize, usize, Vec<String>) {
    let mut cfg = ImeConfig::default();
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    cfg.contextual_prediction = true;
    let mut eng = PinyinEngineV2::with_layered_dict(Arc::clone(dict), cfg);
    if poisoned {
        let poison_ud = build_poisoned_user_dict(now_ms);
        eng.merge_user_dict_delta(&poison_ud.export_delta(0, 512));
    }

    let cases = single_letter_priors();
    let mut top1 = 0usize;
    let mut top3 = 0usize;
    let mut misses = Vec::new();
    for (k, exp) in cases {
        eng.reset();
        let t0 = Instant::now();
        eng.process_key(KeyEvent::char_key(k.chars().next().unwrap()));
        lat_us.push(t0.elapsed().as_micros() as u32);
        *evals += 1;

        let cands = eng.all_candidates();
        let got1 = cands.first().map(|c| c.text.as_str()).unwrap_or("");
        if got1 == *exp {
            top1 += 1;
        } else {
            let preview: Vec<&str> = cands.iter().take(4).map(|c| c.text.as_str()).collect();
            misses.push(format!(
                "'{k}' -> got '{got1}' exp '{exp}' top4={preview:?}"
            ));
        }
        if cands.iter().take(3).any(|c| c.text == *exp) {
            top3 += 1;
        }
    }
    (top1, top3, cases.len(), misses)
}

fn run_corpus_parallel(
    dict: &Arc<LayeredDictionary>,
    items: &[WordEvalItem],
    target_keystrokes: usize,
    max_rounds: usize,
) -> (u64, usize, usize, usize, usize, Vec<String>, Vec<u32>) {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(8)
        .min(24);
    let chunk_size = (items.len() / threads).max(1);
    let rounds = (target_keystrokes / items.iter().map(|i| i.code.len()).sum::<usize>().max(1))
        .clamp(1, max_rounds);

    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for chunk in items.chunks(chunk_size) {
            let d = Arc::clone(dict);
            handles.push(s.spawn(move || {
                let mut eng = PinyinEngineV2::with_layered_dict(d, ImeConfig::default());
                let mut evals = 0u64;
                let mut words = 0usize;
                let mut top1 = 0usize;
                let mut top3 = 0usize;
                let mut top5 = 0usize;
                let mut lats = Vec::with_capacity(chunk.len() * 6);
                let mut bad_samples: Vec<(u32, String)> = Vec::new();

                for pass in 0..rounds {
                    let record_lat = pass == 0;
                    for item in chunk {
                        eng.reset();
                        let mut c_last = 0;
                        let bytes = item.code.as_bytes();
                        for (idx, &b) in bytes.iter().enumerate() {
                            let t0 = Instant::now();
                            eng.process_key(KeyEvent::char_key(b as char));
                            evals += 1;
                            if record_lat && (idx & 3) == 0 {
                                lats.push(t0.elapsed().as_micros() as u32);
                            }
                            c_last = idx + 1;
                        }
                        let _ = c_last;
                        let all = eng.all_candidates();
                        words += 1;
                        let got1 = all.first().map(|c| c.text.as_str()).unwrap_or("");
                        if got1 == item.expected {
                            top1 += 1;
                        } else if pass == 0 && bad_samples.len() < 60 {
                            let t3: Vec<&str> =
                                all.iter().take(3).map(|c| c.text.as_str()).collect();
                            bad_samples.push((
                                item.weight,
                                format!(
                                    "[w={}] '{}' -> got '{}' exp '{}' (top3={:?})",
                                    item.weight, item.code, got1, item.expected, t3
                                ),
                            ));
                        }
                        if all.iter().take(3).any(|c| c.text == item.expected) {
                            top3 += 1;
                        }
                        if all.iter().take(5).any(|c| c.text == item.expected) {
                            top5 += 1;
                        }
                    }
                }
                (evals, words, top1, top3, top5, bad_samples, lats)
            }));
        }

        let mut total_evals = 0u64;
        let mut total_words = 0usize;
        let mut total_top1 = 0usize;
        let mut total_top3 = 0usize;
        let mut total_top5 = 0usize;
        let mut all_bad: Vec<(u32, String)> = Vec::new();
        let mut all_lats = Vec::with_capacity(250_000);

        for h in handles {
            let (ev, w, t1, t3, t5, bad, lats) = h.join().unwrap();
            total_evals += ev;
            total_words += w;
            total_top1 += t1;
            total_top3 += t3;
            total_top5 += t5;
            all_bad.extend(bad);
            all_lats.extend(lats);
        }
        all_bad.sort_by_key(|a| std::cmp::Reverse(a.0));
        let top_bad = all_bad.into_iter().take(25).map(|(_, s)| s).collect();
        (
            total_evals,
            total_words,
            total_top1,
            total_top3,
            total_top5,
            top_bad,
            all_lats,
        )
    })
}

fn run_misc_suites(dict: &Arc<LayeredDictionary>, repeat: usize) -> (u64, String, Vec<u32>) {
    let sentences = core_sentence_cases();
    let initials = [
        ("nh", "你好"),
        ("zg", "中国"),
        ("wm", "我们"),
        ("jt", "今天"),
        ("xz", "现在"),
        ("sm", "什么"),
        ("zm", "怎么"),
        ("srf", "输入法"),
        ("wmks", "我们开始"),
        ("jttq", "今天天气"),
        ("rgzn", "人工智能"),
        ("dzsw", "电子商务"),
        // Round 39: +18 Modern Everyday & Tech Initialisms (30 total)
        ("jtb", "剪贴板"),
        ("dm", "代码"),
        ("gx", "关系"),
        ("tb", "同步"),
        ("wsm", "为什么"),
        ("bzd", "不知道"),
        ("zmb", "怎么办"),
        ("rmb", "人民币"),
        ("dmx", "大模型"),
        ("kjj", "快捷键"),
        ("ewm", "二维码"),
        ("gtz", "高铁站"),
        ("cxy", "程序员"),
        ("sjk", "数据库"),
        ("llq", "浏览器"),
        ("fwq", "服务器"),
        ("yhty", "用户体验"),
        ("dddjm", "端到端加密"),
    ];
    let fuzzy_cases = [
        ("zhidao", "知道"),
        ("zidao", "知道"),
        ("shuru", "输入"),
        ("suru", "输入"),
        ("nihao", "你好"),
        ("lihao", "你好"),
        ("fan", "反"),
        ("han", "汉"),
        ("rengong", "人工"),
        ("lengong", "人工"),
        ("shijian", "时间"),
        ("shijiang", "时间"),
        ("lueduo", "掠夺"),
        ("lvxing", "旅行"),
        // Round 42: +16 Comprehensive 13-Pair + Double-Fuzzy Stress Cases (30 total)
        ("lanjin", "南京"),
        ("senlin", "神灵"),
        ("lanfan", "南方"),
        ("zongguo", "中国"),
        ("cengxu", "程序"),
        ("luanjian", "软件"),
        ("senghuo", "生活"),
        ("cenggong", "成功"),
        ("guanzhou", "广州"),
        ("cuanxin", "创新"),
        ("fujian", "福建"),
        ("funan", "湖南"),
        ("gafei", "咖啡"),
        ("yingyue", "音乐"),
        ("lenzhen", "认真"),
        ("qinchu", "清楚"),
    ];
    let mixed_en_cases = [
        ("github", "GitHub", false),
        ("python", "Python", false),
        ("vscode", "VSCode", false),
        ("chatgpt", "ChatGPT", false),
        ("rust", "Rust", false),
        ("docker", "Docker", false),
        ("deepseek", "DeepSeek", false),
        ("cloudflare", "Cloudflare", false),
        ("tactinput", "TactInput", false),
        ("openai", "OpenAI", false),
        ("claude", "Claude", false),
        ("gemini", "Gemini", false),
        ("kubernetes", "Kubernetes", false),
        ("typescript", "TypeScript", false),
        ("markdown", "Markdown", false),
        ("api", "API", false),
        ("json", "JSON", false),
        ("ok", "OK", false),
        ("woyongPython", "我用 Python", true),
        ("niyongGitHub", "你用 GitHub", true),
        ("woyongVSCode", "我用 VSCode", true),
        ("dakaiChrome", "打开Chrome", false),
        ("peizhiWiFi", "配置WiFi", false),
        ("cyuyan", "C语言", false),
        ("upan", "U盘", false),
        ("bzhan", "B站", false),
    ];
    let apostrophe_cases = [
        ("xi'an", "西安"),
        ("fang'an", "方案"),
        ("fan'an", "翻案"),
        ("chang'an", "长安"),
        ("shang'e", "上颚"),
        ("shan'ge", "山歌"),
        ("tian'an'men", "天安门"),
        ("ming'e", "名额"),
        ("ping'an", "平安"),
        ("hai'ou", "海鸥"),
        ("pi'ao", "皮袄"),
        ("ku'ai", "酷爱"),
        ("ji'e", "饥饿"),
        ("nv'er", "女儿"),
        ("xian'er", "鲜儿"),
    ];

    let mut eng = PinyinEngineV2::with_layered_dict(Arc::clone(dict), ImeConfig::default());
    let mut cfg_sp = ImeConfig::default();
    cfg_sp.mixed_en.auto_space_between_zh_en = true;
    let mut eng_sp = PinyinEngineV2::with_layered_dict(Arc::clone(dict), cfg_sp);
    let cfg_fz = ImeConfig {
        fuzzy: FuzzyPinyinConfig::all_enabled(),
        ..ImeConfig::default()
    };
    let mut eng_fz = PinyinEngineV2::with_layered_dict(Arc::clone(dict), cfg_fz);

    let mut evals = 0u64;
    let mut lats = Vec::with_capacity(40_000);

    let (mut s_t1, mut s_t3, mut s_n) = (0, 0, 0);
    let (mut i_t1, mut i_t3, mut i_n) = (0, 0, 0);
    let (mut f_t3, mut f_n) = (0, 0);
    let (mut m_t3, mut m_n) = (0, 0);
    let (mut a_t1, mut a_n) = (0, 0);
    let mut extra_misses = Vec::new();

    for r in 0..repeat {
        for (inp, exp) in &sentences {
            eng.reset();
            for ch in inp.chars() {
                let t0 = Instant::now();
                eng.process_key(KeyEvent::char_key(ch));
                evals += 1;
                if r == 0 {
                    lats.push(t0.elapsed().as_micros() as u32);
                }
            }
            let cands = eng.all_candidates();
            s_n += 1;
            let got1 = cands.first().map(|c| c.text.as_str()).unwrap_or("");
            if got1 == *exp {
                s_t1 += 1;
            } else if r == 0 && extra_misses.len() < 35 {
                extra_misses.push(format!("[Sentence] '{inp}' -> '{got1}' exp '{exp}'"));
            }
            if cands.iter().take(3).any(|c| c.text == *exp) {
                s_t3 += 1;
            }
        }
        for (inp, exp) in &initials {
            eng.reset();
            for ch in inp.chars() {
                eng.process_key(KeyEvent::char_key(ch));
                evals += 1;
            }
            let cands = eng.all_candidates();
            i_n += 1;
            if cands.first().map(|c| c.text.as_str()) == Some(*exp) {
                i_t1 += 1;
            } else if r == 0 && extra_misses.len() < 38 {
                let top3: Vec<&str> = cands.iter().take(3).map(|c| c.text.as_str()).collect();
                extra_misses.push(format!(
                    "[Initial-Top1] '{inp}' -> top3={top3:?} exp '{exp}'"
                ));
            }
            if cands.iter().take(5).any(|c| c.text == *exp) {
                i_t3 += 1;
            }
        }
        for (inp, exp) in &fuzzy_cases {
            eng_fz.reset();
            for ch in inp.chars() {
                eng_fz.process_key(KeyEvent::char_key(ch));
                evals += 1;
            }
            let cands = eng_fz.all_candidates();
            f_n += 1;
            if cands.iter().take(5).any(|c| c.text == *exp) {
                f_t3 += 1;
            } else if r == 0 && extra_misses.len() < 40 {
                let top3: Vec<&str> = cands.iter().take(3).map(|c| c.text.as_str()).collect();
                extra_misses.push(format!("[Fuzzy] '{inp}' -> top3={top3:?} exp '{exp}'"));
            }
        }
        for (inp, exp, use_space) in &mixed_en_cases {
            let e = if *use_space { &mut eng_sp } else { &mut eng };
            e.reset_focus_context();
            let mut committed_prefix = String::new();
            for ch in inp.chars() {
                let res = e.process_key(KeyEvent::char_key(ch));
                if let Some(c) = res.committed {
                    committed_prefix.push_str(&c);
                }
                evals += 1;
            }
            let cands = e.all_candidates();
            m_n += 1;
            let matched = if !committed_prefix.is_empty() {
                let sp = e.process_key(KeyEvent::simple(KeyCode::Space));
                evals += 1;
                if let Some(c) = sp.committed {
                    committed_prefix.push_str(&c);
                }
                committed_prefix == *exp
            } else {
                cands.iter().take(3).any(|c| c.text == *exp)
            };
            if matched {
                m_t3 += 1;
            } else if r == 0 && extra_misses.len() < 45 {
                let top3: Vec<&str> = cands.iter().take(3).map(|c| c.text.as_str()).collect();
                extra_misses.push(format!(
                    "[MixedEN] '{inp}' -> committed='{committed_prefix}' top3={top3:?} exp '{exp}'"
                ));
            }
        }
        for (inp, exp) in &apostrophe_cases {
            eng.reset();
            for ch in inp.chars() {
                eng.process_key(KeyEvent::char_key(ch));
                evals += 1;
            }
            let cands = eng.all_candidates();
            a_n += 1;
            if cands.first().map(|c| c.text.as_str()) == Some(*exp) {
                a_t1 += 1;
            } else if r == 0 && extra_misses.len() < 50 {
                let got1 = cands.first().map(|c| c.text.as_str()).unwrap_or("");
                extra_misses.push(format!("[Apostrophe] '{inp}' -> '{got1}' exp '{exp}'"));
            }
        }
        // Long adversarial jitter sequence & backspace
        eng.reset();
        for ch in "zhegechangjuziceyixiachangduxingnenghejiemaqiwendingxing".chars() {
            eng.process_key(KeyEvent::char_key(ch));
            evals += 1;
        }
        for _ in 0..8 {
            eng.process_key(KeyEvent::simple(KeyCode::Backspace));
            evals += 1;
        }
    }

    // Suite I: Stateful user_dict learning + isolation + demotion + surrounding context
    let (mut i_ok, mut i_tot) = (0usize, 0usize);
    let mut i_misses = Vec::new();
    {
        let st_cfg = ImeConfig {
            contextual_prediction: true,
            ..ImeConfig::default()
        };
        let mut st = PinyinEngineV2::with_layered_dict(Arc::clone(dict), st_cfg);
        let base_ms = 1_700_000_000_000u64;
        let poison_words = [
            ("diedai", "die dai", "迭代"),
            ("dierhang", "di er hang", "第二行"),
            ("shurufa", "shu ru fa", "输入法"),
            ("shuru", "shu ru", "输入"),
            ("women", "wo men", "我们"),
            ("baokuo", "bao kuo", "包括"),
            ("zhege", "zhe ge", "这个"),
            ("yijing", "yi jing", "已经"),
            ("ruguo", "ru guo", "如果"),
            ("meiyou", "mei you", "没有"),
        ];
        for step in 0..10u64 {
            let ts = base_ms + step * 500;
            st.set_now_ms_override(Some(ts));
            for &(code, syls, text) in &poison_words {
                st.user_dict_mut()
                    .record_commit(code, syls, text, false, ts, "eval");
            }
            evals += poison_words.len() as u64;
        }
        for step in 0..4u64 {
            let ts = base_ms + 5_000 + step * 300;
            st.user_dict_mut().record_bigram("工作", "流程", ts);
            evals += 1;
        }
        // Check learned full words promote to #1 while all 8 single-letter keys remain clean
        for (inp, exp) in [
            ("diedai", "迭代"),
            ("dierhang", "第二行"),
            ("shurufa", "输入法"),
            ("d", "的"),
            ("s", "是"),
            ("w", "我"),
            ("b", "不"),
            ("z", "在"),
            ("y", "一"),
            ("r", "人"),
            ("m", "没"),
        ] {
            st.reset();
            for ch in inp.chars() {
                st.process_key(KeyEvent::char_key(ch));
                evals += 1;
            }
            let got1 = st
                .all_candidates()
                .first()
                .map(|c| c.text.clone())
                .unwrap_or_default();
            i_tot += 1;
            if got1 == exp {
                i_ok += 1;
            } else {
                i_misses.push(format!("[Stateful] '{inp}' -> '{got1}' exp '{exp}'"));
            }
        }
        // Personal user bigram boost + decoding verification
        i_tot += 1;
        let bg_boost = st
            .user_dict()
            .bigram_boost_for_context("工作", "流程", base_ms + 6_500);
        st.reset();
        st.set_now_ms_override(Some(base_ms + 6_500));
        st.set_surrounding_context("工作");
        for ch in "liucheng".chars() {
            st.process_key(KeyEvent::char_key(ch));
            evals += 1;
        }
        let bg_top1 = st
            .all_candidates()
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        if bg_boost > 0 && bg_top1 == "流程" {
            i_ok += 1;
        } else {
            i_misses.push(format!(
                "[UserBigram] boost={bg_boost}, '工作+liucheng' -> '{bg_top1}' exp '流程'"
            ));
        }
        // Surrounding context checks
        let ctx_checks = [
            ("穿了两件", "maoyi", "毛衣"),
            ("戴上", "yanjing", "眼镜"),
            ("忘带", "yaoshi", "钥匙"),
            ("写一份", "jianli", "简历"),
            ("异步", "xiecheng", "协程"),
            ("央行", "jiangxi", "降息"),
            ("买一辆", "weilai", "蔚来"),
            ("开", "jike", "极氪"),
            ("买", "luoji", "罗技"),
            ("去", "huaxue", "滑雪"),
            ("听", "boke", "播客"),
            ("买", "fushi", "富士"),
            ("买", "geli", "格力"),
            ("买", "huashuo", "华硕"),
            ("显卡", "xiancun", "显存"),
            ("明天上午", "shidian", "十点"),
            ("去附近的", "yinhang", "银行"),
            ("我是", "tade", "他的"),
        ];
        for (ctx_txt, inp, exp) in ctx_checks {
            st.reset();
            st.set_surrounding_context(ctx_txt);
            for ch in inp.chars() {
                st.process_key(KeyEvent::char_key(ch));
                evals += 1;
            }
            let got1 = st
                .all_candidates()
                .first()
                .map(|c| c.text.clone())
                .unwrap_or_default();
            i_tot += 1;
            if got1 == exp {
                i_ok += 1;
            } else {
                let top3: Vec<String> = st
                    .all_candidates()
                    .into_iter()
                    .take(3)
                    .map(|c| c.text)
                    .collect();
                i_misses.push(format!(
                    "[Context '{ctx_txt}'] '{inp}' -> top3={top3:?} exp '{exp}'"
                ));
            }
        }
        // Demote check
        st.demote_user_word("diedai", "迭代");
        st.remove_user_word("diedai", "迭代");
        st.reset();
        st.set_surrounding_context("");
        for ch in "d".chars() {
            st.process_key(KeyEvent::char_key(ch));
            evals += 1;
        }
        i_tot += 1;
        if st.all_candidates().first().map(|c| c.text.as_str()) == Some("的") {
            i_ok += 1;
        } else {
            i_misses.push("[Stateful-Demote] 'd' != '的'".to_string());
        }
    }

    // Suite J: Mid-word prefix stability (`3c` / `3c-tail`) + adversarial inputs
    let (mut j_ok, mut j_tot) = (0usize, 0usize);
    let mut j_misses = Vec::new();
    let prefix_cases = [
        ("zhongg", "中国"),
        ("shuruf", "输入法"),
        ("jisuanj", "计算机"),
        ("jiantieba", "剪贴板"),
        ("rengongzh", "人工智能"),
        ("woxianz", "我现在"),
        ("jintiant", "今天天"),
        ("duandaod", "端到端"),
        ("kuaijiej", "快捷键"),
        ("kaifareny", "开发人员"),
        ("damox", "大模型"),
        ("shujuk", "数据库"),
        ("fuwuq", "服务器"),
        ("liulanq", "浏览器"),
        ("wenjianj", "文件夹"),
        ("zhuangtail", "状态栏"),
        ("houxuanc", "候选词"),
        ("yuyanmox", "语言模型"),
    ];
    for (inp, exp) in prefix_cases {
        eng.reset();
        for ch in inp.chars() {
            eng.process_key(KeyEvent::char_key(ch));
            evals += 1;
        }
        let cands = eng.all_candidates();
        j_tot += 1;
        if cands.iter().take(3).any(|c| c.text == exp) {
            j_ok += 1;
        } else {
            let top3: Vec<&str> = cands.iter().take(3).map(|c| c.text.as_str()).collect();
            j_misses.push(format!("[Prefix] '{inp}' -> top3={top3:?} exp '{exp}'"));
        }
    }
    for adv in [
        "zzzzzzzzzz",
        "vvvvvv",
        "vvvvvvvvvv",
        "qqqqqqqq",
        "qvqvqv",
        "iiiuuu",
        "abcdefghijklmnopqrstuvwxyz",
        "zhegechangjuziceyixiachangduxingnenghejiemaqiwendingxingceshi",
        "woxianzaiyaoceshiyigechaochangdepinyinjuzikanjiekouhuibuhuibengkui",
    ] {
        eng.reset();
        for ch in adv.chars() {
            eng.process_key(KeyEvent::char_key(ch));
            evals += 1;
        }
        j_tot += 1;
        let cands = eng.all_candidates();
        if !cands.is_empty() && cands.len() <= 256 {
            j_ok += 1;
        } else {
            j_misses.push(format!(
                "[Adversarial] '{adv}' unexpected candidates len={}",
                cands.len()
            ));
        }
    }
    // Rapid PageDown/PageUp/Backspace/Escape cycle stress check
    {
        eng.reset();
        for ch in "zhegechangjuziceyixiaxingneng".chars() {
            eng.process_key(KeyEvent::char_key(ch));
            evals += 1;
        }
        for _ in 0..3 {
            eng.process_key(KeyEvent::simple(KeyCode::PageDown));
            evals += 1;
        }
        for _ in 0..2 {
            eng.process_key(KeyEvent::simple(KeyCode::PageUp));
            evals += 1;
        }
        for _ in 0..12 {
            eng.process_key(KeyEvent::simple(KeyCode::Backspace));
            evals += 1;
        }
        eng.process_key(KeyEvent::simple(KeyCode::Escape));
        evals += 1;
        for ch in "nihao".chars() {
            eng.process_key(KeyEvent::char_key(ch));
            evals += 1;
        }
        j_tot += 1;
        let got1 = eng
            .all_candidates()
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        if got1 == "你好" {
            j_ok += 1;
        } else {
            j_misses.push(format!("[Stress-Escape] 'nihao' -> '{got1}' exp '你好'"));
        }
    }

    // Suite K: Real-World Homophones & Spoken/Tech Vocabulary Stress
    let homophone_cases = [
        ("shidian", "十点"),
        ("maoyi", "贸易"),
        ("yijian", "意见"),
        ("shiyong", "使用"),
        ("lianjie", "链接"),
        ("chongqi", "重启"),
        ("jishi", "及时"),
        ("yinhang", "银行"),
        ("fangan", "方案"),
        ("gengxin", "更新"),
        ("jiantieban", "剪贴板"),
        ("tade", "他的"),
        ("haiyao", "还要"),
        ("anqi", "按期"),
        ("shijian", "时间"),
        ("gongzuo", "工作"),
        ("kaifa", "开发"),
        ("tuili", "推理"),
        ("moxing", "模型"),
        ("shuju", "数据"),
        ("waimai", "外卖"),
        ("gaotie", "高铁"),
        ("huoguo", "火锅"),
        ("dushi", "都市"),
        ("shouci", "首次"),
        ("ziti", "字体"),
        ("youyu", "由于"),
        ("jianli", "建立"),
        ("yanjing", "眼睛"),
        ("yaoshi", "要是"),
        ("yibu", "一步"),
        ("anjian", "案件"),
        ("sisuo", "思索"),
        ("zhuban", "主办"),
        ("qidian", "起点"),
        ("weilai", "未来"),
        ("jike", "即可"),
        ("huaxue", "化学"),
        ("luoji", "逻辑"),
        ("huashuo", "话说"),
        ("boke", "博客"),
        ("fushi", "服饰"),
        ("jiangxi", "江西"),
        ("huiche", "回车"),
        ("kafei", "咖啡"),
        ("naicha", "奶茶"),
        ("zhifu", "支付"),
        ("kuaidi", "快递"),
        ("fapiao", "发票"),
        ("jiaban", "加班"),
        ("mianshi", "面试"),
        ("damoxing", "大模型"),
        ("zhinengti", "智能体"),
        ("tishici", "提示词"),
        ("shangxiawen", "上下文"),
        ("juyuwang", "局域网"),
        ("erweima", "二维码"),
        ("chongdianbao", "充电宝"),
        ("bianlidian", "便利店"),
        ("xinyongka", "信用卡"),
        ("shenghuo", "生活"),
        ("chenggong", "成功"),
        ("wenti", "问题"),
        ("bangzhu", "帮助"),
        ("jianyi", "建议"),
        ("xiangmu", "项目"),
        ("pingtai", "平台"),
        ("fuwuqi", "服务器"),
        ("liulanqi", "浏览器"),
        ("shujuku", "数据库"),
        ("wenjianjia", "文件夹"),
        ("kuaijiejian", "快捷键"),
        ("houxuanci", "候选词"),
        ("renwulan", "任务栏"),
        ("zhuangtailan", "状态栏"),
        ("duandaoduan", "端到端"),
        ("jiamichuanshu", "加密传输"),
        ("zidingyi", "自定义"),
        ("kaifang", "开放"),
        ("kaiyuan", "开源"),
        ("jiejue", "解决"),
        ("youhua", "优化"),
        ("wending", "稳定"),
        ("liuchang", "流畅"),
        ("anquan", "安全"),
        ("kuaisu", "快速"),
        ("zhunque", "准确"),
        ("xiaolv", "效率"),
        ("zhiliang", "质量"),
        ("xuexi", "学习"),
        ("taolun", "讨论"),
        ("kaoshi", "考试"),
        ("biye", "毕业"),
        ("lunwen", "论文"),
        ("baogao", "报告"),
        ("huiyi", "会议"),
        ("zhoubao", "周报"),
        ("tongzhi", "通知"),
        ("xiaoxi", "消息"),
        ("youjian", "邮件"),
        ("dianhua", "电话"),
        ("dizhi", "地址"),
        ("gongsi", "公司"),
        ("xuexiao", "学校"),
        ("yiyuan", "医院"),
        ("chaoshi", "超市"),
        ("jichang", "机场"),
        ("ditie", "地铁"),
        ("feiji", "飞机"),
        ("jiudian", "酒店"),
        ("dianying", "电影"),
        ("yinyue", "音乐"),
        ("youxi", "游戏"),
        ("shucai", "蔬菜"),
        ("shuiguo", "水果"),
        ("pingguo", "苹果"),
        ("xigua", "西瓜"),
        ("yusan", "雨伞"),
        ("yifu", "衣服"),
        ("yurongfu", "羽绒服"),
        ("xiezi", "鞋子"),
        ("qianbao", "钱包"),
        ("diannao", "电脑"),
        ("shouji", "手机"),
        ("jianpan", "键盘"),
        ("shubiao", "鼠标"),
        ("xianshiqi", "显示器"),
        ("luyouqi", "路由器"),
        ("erji", "耳机"),
        ("chongdianqi", "充电器"),
        ("shujuxian", "数据线"),
        ("neicun", "内存"),
        ("xiancun", "现存"),
        ("suanli", "算力"),
        ("cangku", "仓库"),
        ("fenzhi", "分支"),
        ("tijiao", "提交"),
        ("hebing", "合并"),
        ("bushu", "部署"),
        ("jiankong", "监控"),
        ("rizhi", "日志"),
        ("huancun", "缓存"),
        ("suanfa", "算法"),
        ("jiekou", "接口"),
        ("kuangjia", "框架"),
        ("zujian", "组件"),
        ("mokuai", "模块"),
        ("chajian", "插件"),
        ("jiaoben", "脚本"),
    ];
    let (mut k_t1, mut k_t3, mut k_tot) = (0usize, 0usize, 0usize);
    let mut k_misses = Vec::new();
    for (inp, exp) in homophone_cases {
        eng.reset();
        for ch in inp.chars() {
            eng.process_key(KeyEvent::char_key(ch));
            evals += 1;
        }
        let cands = eng.all_candidates();
        k_tot += 1;
        let got1 = cands.first().map(|c| c.text.as_str()).unwrap_or("");
        if got1 == exp {
            k_t1 += 1;
        } else {
            let top3: Vec<&str> = cands.iter().take(3).map(|c| c.text.as_str()).collect();
            k_misses.push(format!(
                "[Homophone] '{inp}' -> '{got1}' exp '{exp}' top3={top3:?}"
            ));
        }
        if cands.iter().take(3).any(|c| c.text == exp) {
            k_t3 += 1;
        }
    }

    // Suite L: Commercial-Grade Modern Noun Parity & Anti-Archaic Audit
    let noun_top1_cases = [
        // Apps / Platforms / Logistics / Payments
        ("weixin", "微信"),
        ("douyin", "抖音"),
        ("xiaohongshu", "小红书"),
        ("zhifubao", "支付宝"),
        ("taobao", "淘宝"),
        ("jingdong", "京东"),
        ("pinduoduo", "拼多多"),
        ("meituan", "美团"),
        ("eleme", "饿了么"),
        ("didi", "滴滴"),
        ("gaode", "高德"),
        ("bilibili", "哔哩哔哩"),
        ("zhihu", "知乎"),
        ("weibo", "微博"),
        ("wangyiyun", "网易云"),
        ("feishu", "飞书"),
        ("dingding", "钉钉"),
        ("qiyeweixin", "企业微信"),
        ("tengxunhuiyi", "腾讯会议"),
        ("jinshanwendang", "金山文档"),
        ("shimowendang", "石墨文档"),
        ("xiecheng", "携程"),
        ("feizhu", "飞猪"),
        ("xianyu", "闲鱼"),
        ("dewu", "得物"),
        ("hema", "盒马"),
        ("shunfeng", "顺丰"),
        ("yuantong", "圆通"),
        ("zhongtong", "中通"),
        ("shentong", "申通"),
        ("yunda", "韵达"),
        ("cainiao", "菜鸟"),
        ("jitu", "极兔"),
        ("aiqiyi", "爱奇艺"),
        ("youku", "优酷"),
        ("kuaishou", "快手"),
        ("huya", "虎牙"),
        ("douyu", "斗鱼"),
        ("ximalaya", "喜马拉雅"),
        ("erweima", "二维码"),
        ("fukuanma", "付款码"),
        ("xiaochengxu", "小程序"),
        ("pengyouquan", "朋友圈"),
        // Autos / Brands / F&B / Tech
        ("biyadi", "比亚迪"),
        ("tesila", "特斯拉"),
        ("xiaopeng", "小鹏"),
        ("wenjie", "问界"),
        ("ningdeshidai", "宁德时代"),
        ("maotai", "茅台"),
        ("ruixing", "瑞幸"),
        ("xicha", "喜茶"),
        ("naixue", "奈雪"),
        ("mixuebingcheng", "蜜雪冰城"),
        ("bawangchaji", "霸王茶姬"),
        ("haidilao", "海底捞"),
        ("kendeji", "肯德基"),
        ("maidanglao", "麦当劳"),
        ("xingbake", "星巴克"),
        ("pangdonglai", "胖东来"),
        ("shanmu", "山姆"),
        ("youyiku", "优衣库"),
        ("paopaomate", "泡泡玛特"),
        ("dajiang", "大疆"),
        ("leishe", "雷蛇"),
        ("meide", "美的"),
        ("haier", "海尔"),
        ("geli", "格力"),
        ("chongdianbao", "充电宝"),
        ("chongdianzhuang", "充电桩"),
        ("xinnengyuan", "新能源"),
        ("hongmeng", "鸿蒙"),
        ("yingweida", "英伟达"),
        ("taijidian", "台积电"),
        ("asimai", "阿斯麦"),
        ("zhongxinguoji", "中芯国际"),
        ("shuaxinlv", "刷新率"),
        ("shenduqiusuo", "深度求索"),
        ("sougou", "搜狗"),
        ("xunfei", "讯飞"),
        ("baidushurufa", "百度输入法"),
        ("weixinshurufa", "微信输入法"),
        // Cuisine / Finance / Health / Sports / ACG
        ("malatang", "麻辣烫"),
        ("luosifen", "螺蛳粉"),
        ("suancaiyu", "酸菜鱼"),
        ("xiaolongxia", "小龙虾"),
        ("guobaorou", "锅包肉"),
        ("maoxuewang", "毛血旺"),
        ("gongbaojiding", "宫保鸡丁"),
        ("yuxiangrousi", "鱼香肉丝"),
        ("mapodoufu", "麻婆豆腐"),
        ("hongshaorou", "红烧肉"),
        ("tangcupaigu", "糖醋排骨"),
        ("sanwenyu", "三文鱼"),
        ("yangzhiganlu", "杨枝甘露"),
        ("shengyenatie", "生椰拿铁"),
        ("bingmeishi", "冰美式"),
        ("dongningcha", "冻柠茶"),
        ("papagan", "耙耙柑"),
        ("shebao", "社保"),
        ("gongjijin", "公积金"),
        ("yibao", "医保"),
        ("geshui", "个税"),
        ("fangdai", "房贷"),
        ("chedai", "车贷"),
        ("xinyongka", "信用卡"),
        ("zhuanzhang", "转账"),
        ("huankuan", "还款"),
        ("baoxiao", "报销"),
        ("fapiao", "发票"),
        ("tiaoxiu", "调休"),
        ("nianjia", "年假"),
        ("nianzhongjiang", "年终奖"),
        ("beidiao", "背调"),
        ("huilv", "汇率"),
        ("gupiao", "股票"),
        ("jijin", "基金"),
        ("qihuo", "期货"),
        ("zhaiquan", "债券"),
        ("dingtou", "定投"),
        ("jiacang", "加仓"),
        ("qingcang", "清仓"),
        ("zhisun", "止损"),
        ("bitebi", "比特币"),
        ("guahao", "挂号"),
        ("tijian", "体检"),
        ("yimiao", "疫苗"),
        ("hesuan", "核酸"),
        ("kangyuan", "抗原"),
        ("liugan", "流感"),
        ("fashao", "发烧"),
        ("kesou", "咳嗽"),
        ("shimian", "失眠"),
        ("jiaolv", "焦虑"),
        ("jianshen", "健身"),
        ("luying", "露营"),
        ("qixing", "骑行"),
        ("chonglang", "冲浪"),
        ("malasong", "马拉松"),
        ("danmu", "弹幕"),
        ("dianjing", "电竞"),
        ("manzhan", "漫展"),
        ("erciyuan", "二次元"),
        ("guoman", "国漫"),
        ("fanju", "番剧"),
        ("shouban", "手办"),
        ("manghe", "盲盒"),
        ("jubensha", "剧本杀"),
        ("mishitaotuo", "密室逃脱"),
        ("yanchanghui", "演唱会"),
        ("yinyuejie", "音乐节"),
        // Cities / Polyphone Places / Landmarks / Universities / Global
        ("xiongan", "雄安"),
        ("chengdu", "成都"),
        ("chongqing", "重庆"),
        ("wuhan", "武汉"),
        ("nanjing", "南京"),
        ("suzhou", "苏州"),
        ("changsha", "长沙"),
        ("xiamen", "厦门"),
        ("qingdao", "青岛"),
        ("sanya", "三亚"),
        ("haerbin", "哈尔滨"),
        ("wulumuqi", "乌鲁木齐"),
        ("bengbu", "蚌埠"),
        ("chaoyang", "朝阳"),
        ("haidian", "海淀"),
        ("pudong", "浦东"),
        ("lujiazui", "陆家嘴"),
        ("waitan", "外滩"),
        ("qinghuadaxue", "清华大学"),
        ("beijingdaxue", "北京大学"),
        ("niuyue", "纽约"),
        ("lundun", "伦敦"),
        ("dongjing", "东京"),
        ("xinjiapo", "新加坡"),
        ("sitanfu", "斯坦福"),
    ];
    let noun_top3_cases = [
        ("weilai", "蔚来"),
        ("jike", "极氪"),
        ("luoji", "罗技"),
        ("huashuo", "华硕"),
        ("fushi", "富士"),
        ("huaxue", "滑雪"),
        ("huiche", "回撤"),
        ("jiangxi", "降息"),
        ("boke", "播客"),
        ("jili", "吉利"),
        ("zhijia", "智驾"),
        ("luan", "六安"),
    ];
    let archaic_ban = [
        "鲙手", "脍手", "蛮毡", "并纱", "循蜚", "稀诧", "飞翥", "凶闇", "过谩", "坟仓",
    ];
    let (mut l_ok, mut l_tot) = (0usize, 0usize);
    let mut l_misses = Vec::new();
    for (inp, exp) in noun_top1_cases {
        eng.reset();
        for ch in inp.chars() {
            eng.process_key(KeyEvent::char_key(ch));
            evals += 1;
        }
        let cands = eng.all_candidates();
        l_tot += 1;
        let got1 = cands.first().map(|c| c.text.as_str()).unwrap_or("");
        let archaic_hit = cands
            .iter()
            .take(3)
            .any(|c| archaic_ban.contains(&c.text.as_str()));
        if got1 == exp && !archaic_hit {
            l_ok += 1;
        } else {
            let top3: Vec<&str> = cands.iter().take(3).map(|c| c.text.as_str()).collect();
            l_misses.push(format!(
                "[Noun-T1] '{inp}' -> '{got1}' exp '{exp}' archaic={archaic_hit} top3={top3:?}"
            ));
        }
    }
    for (inp, exp) in noun_top3_cases {
        eng.reset();
        for ch in inp.chars() {
            eng.process_key(KeyEvent::char_key(ch));
            evals += 1;
        }
        let cands = eng.all_candidates();
        l_tot += 1;
        if cands.iter().take(5).any(|c| c.text == exp) {
            l_ok += 1;
        } else {
            let top5: Vec<&str> = cands.iter().take(5).map(|c| c.text.as_str()).collect();
            l_misses.push(format!("[Noun-T5] '{inp}' missing '{exp}' top5={top5:?}"));
        }
    }

    extra_misses.extend(i_misses);
    extra_misses.extend(j_misses);
    extra_misses.extend(k_misses);
    extra_misses.extend(l_misses);

    // Suite M: Keystroke Typo & Mixed CN+EN Resilience
    let typo_cases = [
        // Adjacent transpositions
        ("wmoen", "我们"),
        ("nhiao", "你好"),
        ("shenem", "什么"),
        ("xainzai", "现在"),
        ("zhdaio", "知道"),
        ("mieyou", "没有"),
        ("jnitian", "今天"),
        ("wneti", "问题"),
        ("gnogzuo", "工作"),
        ("kyei", "可以"),
        // Doubled keys
        ("woomen", "我们"),
        ("niihao", "你好"),
        ("sheenme", "什么"),
        ("jiintian", "今天"),
        // Missing vowels
        ("wmen", "我们"),
        ("shnme", "什么"),
        ("jntian", "今天"),
        // QWERTY adjacent-key slips
        ("nihap", "你好"),
        ("womrn", "我们"),
        ("keyo", "可以"),
        // Mixed CN+EN
        ("woyongpython", "我用Python"),
        ("xiegeapi", "写个API"),
        ("gaigebug", "改个bug"),
        ("peizhidocker", "配置Docker"),
    ];
    let (mut m_ok, mut m_tot) = (0usize, 0usize);
    let mut m_misses = Vec::new();
    for (inp, exp) in typo_cases {
        eng.reset();
        for ch in inp.chars() {
            eng.process_key(KeyEvent::char_key(ch));
            evals += 1;
        }
        let cands = eng.all_candidates();
        m_tot += 1;
        let hit = cands
            .iter()
            .take(3)
            .any(|c| c.text.eq_ignore_ascii_case(exp));
        if hit {
            m_ok += 1;
        } else {
            let top3: Vec<&str> = cands.iter().take(3).map(|c| c.text.as_str()).collect();
            m_misses.push(format!("[Typo/Mix] '{inp}' missing '{exp}' top3={top3:?}"));
        }
    }
    extra_misses.extend(m_misses);

    let summary = format!(
        "  Suite D (Sentences):    Top1={s_t1}/{s_n} ({:.1}%) Top3={s_t3}/{s_n} ({:.1}%)\n  \
         Suite E (Initials):     Top1={i_t1}/{i_n} ({:.1}%) Top5={i_t3}/{i_n} ({:.1}%)\n  \
         Suite F (Fuzzy 13):     Top5={f_t3}/{f_n} ({:.1}%)\n  \
         Suite G (Mixed ZH-EN):  Top3={m_t3}/{m_n} ({:.1}%)\n  \
         Suite H (Apostrophe):   Top1={a_t1}/{a_n} ({:.1}%)\n  \
         Suite I (Stateful/Ctx): Pass={i_ok}/{i_tot} ({:.1}%)\n  \
         Suite J (Prefix/Adv):   Pass={j_ok}/{j_tot} ({:.1}%)\n  \
         Suite K (Homophones):   Top1={k_t1}/{k_tot} ({:.1}%) Top3={k_t3}/{k_tot} ({:.1}%)\n  \
         Suite L (Noun Parity):  Pass={l_ok}/{l_tot} ({:.1}%)\n  \
         Suite M (Typo/Mix-EN):  Top3={m_ok}/{m_tot} ({:.1}%)\n  \
         Extra Misses:\n    {}",
        100.0 * s_t1 as f64 / s_n as f64,
        100.0 * s_t3 as f64 / s_n as f64,
        100.0 * i_t1 as f64 / i_n as f64,
        100.0 * i_t3 as f64 / i_n as f64,
        100.0 * f_t3 as f64 / f_n as f64,
        100.0 * m_t3 as f64 / m_n as f64,
        100.0 * a_t1 as f64 / a_n as f64,
        100.0 * i_ok as f64 / i_tot.max(1) as f64,
        100.0 * j_ok as f64 / j_tot.max(1) as f64,
        100.0 * k_t1 as f64 / k_tot.max(1) as f64,
        100.0 * k_t3 as f64 / k_tot.max(1) as f64,
        100.0 * l_ok as f64 / l_tot.max(1) as f64,
        100.0 * m_ok as f64 / m_tot.max(1) as f64,
        if extra_misses.is_empty() {
            "(none)".to_string()
        } else {
            extra_misses.join("\n    ")
        }
    );
    (evals, summary, lats)
}

fn load_ten_million_sentences() -> Vec<WordEvalItem> {
    core_sentence_cases()
        .iter()
        .map(|&(py, exp)| WordEvalItem {
            code: py.to_string(),
            expected: exp.to_string(),
            weight: 100_000,
        })
        .collect()
}

fn main() {
    let quick = env::args().any(|a| a == "--quick");
    let ten_million = env::args().any(|a| a == "--ten-million");
    let t_start = Instant::now();
    let dict = load_dict();

    let max_words = if ten_million {
        220_000
    } else if quick {
        20_000
    } else {
        150_000
    };
    let target_keystrokes = if ten_million {
        8_500_000
    } else if quick {
        150_000
    } else {
        1_100_000
    };
    let max_rounds = if ten_million { 16 } else { 12 };
    let items = load_corpus_items(max_words);

    let mut total_evals = 0u64;
    let mut all_lats = Vec::with_capacity(450_000);

    let (a1_t1, a1_t3, a1_n, a1_miss) =
        run_single_letter_suite(&dict, false, &mut total_evals, &mut all_lats);
    let (a2_t1, a2_t3, a2_n, a2_miss) =
        run_single_letter_suite(&dict, true, &mut total_evals, &mut all_lats);

    // Suite B: top single chars from corpus (syllable priors)
    let single_chars: Vec<WordEvalItem> = items
        .iter()
        .filter(|it| it.expected.chars().count() == 1 && it.weight >= 10_000)
        .cloned()
        .collect();
    let multi_items: Vec<WordEvalItem> = items.clone();

    let (b_ev, b_w, b_t1, b_t3, b_t5, b_bad, b_lats) = run_corpus_parallel(
        &dict,
        &single_chars,
        if ten_million {
            250_000
        } else if quick {
            5_000
        } else {
            30_000
        },
        if ten_million { 40 } else { 12 },
    );
    total_evals += b_ev;
    all_lats.extend(b_lats);

    let (c_ev, c_w, c_t1, c_t3, c_t5, c_bad, c_lats) =
        run_corpus_parallel(&dict, &multi_items, target_keystrokes, max_rounds);
    total_evals += c_ev;
    all_lats.extend(c_lats);

    if ten_million {
        let sent_items = load_ten_million_sentences();
        let (ds_ev, ds_w, ds_t1, ds_t3, ds_t5, _ds_bad, ds_lats) =
            run_corpus_parallel(&dict, &sent_items, 1_500_000, 600);
        total_evals += ds_ev;
        all_lats.extend(ds_lats);
        println!(
            "  [10M Parallel Sentences]: Words={ds_w} Top1={ds_t1}/{ds_w} ({:.2}%) Top3={ds_t3}/{ds_w} ({:.2}%) Top5={ds_t5}/{ds_w} ({:.2}%)",
            100.0 * ds_t1 as f64 / ds_w.max(1) as f64,
            100.0 * ds_t3 as f64 / ds_w.max(1) as f64,
            100.0 * ds_t5 as f64 / ds_w.max(1) as f64,
        );
    }

    let misc_repeat = if ten_million {
        80
    } else if quick {
        5
    } else {
        80
    };
    let (m_ev, m_summary, m_lats) = run_misc_suites(&dict, misc_repeat);
    total_evals += m_ev;
    all_lats.extend(m_lats);

    all_lats.sort_unstable();
    let p50 = all_lats.get(all_lats.len() / 2).copied().unwrap_or(0);
    let p95 = all_lats
        .get((all_lats.len() * 95) / 100)
        .copied()
        .unwrap_or(0);
    let p99 = all_lats
        .get((all_lats.len() * 99) / 100)
        .copied()
        .unwrap_or(0);

    let elapsed = t_start.elapsed().as_secs_f64();
    let rate = total_evals as f64 / elapsed.max(0.001);
    println!("============================================================");
    println!(
        "TactInput {} IME Eval | Total Keystrokes/Evals: {} ({rate:.0} eval/s) | Elapsed: {:.2}s",
        if ten_million {
            "10M+ SCALE"
        } else if quick {
            "QUICK"
        } else {
            "FULL 1M+"
        },
        total_evals,
        elapsed
    );
    println!(
        "Latency (us): P50={} us | P95={} us | P99={} us ({:.2} ms)",
        p50,
        p95,
        p99,
        p99 as f64 / 1000.0
    );
    println!(
        "  Suite A1 (Single a..z Clean):    Top1={a1_t1}/{a1_n} ({:.1}%) Top3={a1_t3}/{a1_n}",
        100.0 * a1_t1 as f64 / a1_n as f64
    );
    if !a1_miss.is_empty() {
        println!("    A1 Misses: {}", a1_miss.join(" | "));
    }
    println!(
        "  Suite A2 (Single a..z Poisoned): Top1={a2_t1}/{a2_n} ({:.1}%) Top3={a2_t3}/{a2_n}",
        100.0 * a2_t1 as f64 / a2_n as f64
    );
    if !a2_miss.is_empty() {
        println!("    A2 Misses: {}", a2_miss.join(" | "));
    }
    println!(
        "  Suite B (Common Syllables):      Words={b_w} Top1={b_t1}/{b_w} ({:.2}%) Top3={b_t3}/{b_w} ({:.2}%) Top5={b_t5}/{b_w} ({:.2}%)",
        100.0 * b_t1 as f64 / b_w.max(1) as f64,
        100.0 * b_t3 as f64 / b_w.max(1) as f64,
        100.0 * b_t5 as f64 / b_w.max(1) as f64,
    );
    if !b_bad.is_empty() {
        println!(
            "    Top B Misses:\n      {}",
            b_bad
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n      ")
        );
    }
    println!(
        "  Suite C (Corpus Lexicon):        Words={c_w} Top1={c_t1}/{c_w} ({:.2}%) Top3={c_t3}/{c_w} ({:.2}%) Top5={c_t5}/{c_w} ({:.2}%)",
        100.0 * c_t1 as f64 / c_w.max(1) as f64,
        100.0 * c_t3 as f64 / c_w.max(1) as f64,
        100.0 * c_t5 as f64 / c_w.max(1) as f64,
    );
    if !c_bad.is_empty() {
        println!(
            "    Top C Misses:\n      {}",
            c_bad
                .iter()
                .take(15)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n      ")
        );
    }
    println!("{m_summary}");
    println!("============================================================");
}
