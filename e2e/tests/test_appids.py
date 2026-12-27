"""Every fake Game of the harness has an appid of its own: one check's settings (a Skipped game, say) or
appmanifest would otherwise reach another's Game."""

from nightcap_e2e import home
from nightcap_e2e.features import buffer, video


def test_no_two_fake_games_share_an_appid():
    ids = [game.appid for game in vars(home).values() if isinstance(game, home.FakeGame)]
    ids += [*buffer.LENGTH_APPIDS, buffer.SIZE_APPID, buffer.FLOOR_APPID, buffer.MISSING_APPID]
    ids += [video.AV1_APPID, video.HDR_APPID, video.QUALITY_APPID, video.NVENC_APPID]
    assert sorted({i for i in ids if ids.count(i) > 1}) == []
