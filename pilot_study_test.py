"""Regression checks for the pilot study. No game files or Steam access."""
import json,tempfile,unittest
from pathlib import Path
from pilot_study import grid, visual, encounters, iou, predict, relatives, select_classes, study, sha, load

class Pilot(unittest.TestCase):
    def test_clipped_regions(self):
        for i in range(9):
            x,y=i%3*95,i//3*50
            self.assertEqual(grid([x,y,x+10,y+10],200,110),i)
        with self.assertRaises(ValueError):
            grid([0,0,0,20],100,100)

    def test_visual_identity(self):
        self.assertEqual(visual("base_sentry_sapphire"),"base_sentry")
        self.assertEqual(visual("walker_amber"),"walker")
        self.assertEqual(visual("guardian_amber"),"guardian_amber")
        self.assertEqual(visual("summon_rat_sapphire"),"rat")

    def test_scope_and_damage_are_separate(self):
        large=['base_guardian_sapphire','base_sentry','guardian_amber','neutral_midboss',
               'patron_sapphire','shrine_amber','walker']
        names=large+['hero_1','neutral_plant','neutral_lantern','summon_queen','unknown']
        counts=dict.fromkeys(large+['neutral_plant','unknown'],1)
        keep,hold,blocked,omitted=select_classes(names,counts)
        self.assertEqual(keep,['hero_1','neutral_plant'])
        self.assertEqual(hold,['neutral_lantern','unknown'])
        self.assertIn('summon_queen',blocked)
        self.assertEqual(omitted,large)
        with self.assertRaises(ValueError):
            select_classes(names,dict(counts,summon_queen=1))

    def test_only_retained_frames_contribute(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp)
            names=['walker','hero_1','neutral_midboss','neutral_plant']
            rows=[]
            sources=[]
            def save(path,obj):
                path.write_text(json.dumps(obj))
            save(root/'classes.json',names)
            for m,split,frames in [(1,'train',{'mixed':[1,0],'empty':[],'plant':[3]}),
                                   (2,'val',{'hero':[1]})]:
                trace=root/str(m)
                trace.mkdir()
                sources.append(str(m)+'/samples.json')
                save(trace/'samples.json',dict(samples=[dict(origin=dict(file=str(trace/'x')))]))
                evidence=[]
                for stem,indexes in frames.items():
                    image=root/'images'/split/(stem+'.png')
                    label=root/'labels'/split/(stem+'.txt')
                    image.parent.mkdir(parents=True,exist_ok=True)
                    label.parent.mkdir(parents=True,exist_ok=True)
                    image.write_bytes(stem.encode())
                    label.write_text(''.join(f'{i} 0.0625 0.25 0.125 0.0625\n' for i in indexes))
                    clock=dict(tick=20,engine=25,frame_sha256=sha(image))
                    objects=[{'id':i,'class':names[i],'bbox':[0,0,320,160]} for i in indexes]
                    rows.append(dict(id=stem,split=split,view='fly',evidence='reviewed',pooled=False,
                        clock=dict(clock,match_id=m,demo_sha256=str(m)),objects=objects,
                        input=sha(image),output=sha(image),label_sha256=sha(label),source_dimensions=[2560,1440]))
                    candidates=[dict(x,x=160,y=80,depth_m=1,clear=35) for x in objects]
                    candidates.append({'id':5,'class':'walker_amber','clear':35})
                    evidence.append(dict(clock,dimensions=[2560,1440],geometry_only=candidates))
                save(trace/'evidence.json',dict(demo=str(m),frames=evidence))
            save(root/'sources.json',sources)
            (root/'audit.jsonl').write_text(''.join(json.dumps(r)+'\n' for r in rows))
            hits=[{'class':name,'tick':t,'net':t,'team':4,'lost':2,'kind':1,'bullet':t==10,
                   'hero_attacks':t==10,'hero':dict(id=1,serial=1),'unit':dict(id=2,serial=1)}
                  for name in names[2:] for t in (10,15)]
            save(root/'1.json',dict(match_id=1,demo='1',client=1,units='a',hits=hits,
                                    play=dict(start=0,end_exclusive=30)))
            out=root/'filtered'
            study(root,root,root/'sources.json',out)
            report=load(out/'report.json')
            self.assertEqual(load(out/'held.json'),{'mixed':['walker']})
            self.assertFalse((out/'images/train/mixed.png').exists())
            self.assertEqual((out/'labels/train/empty.txt').read_bytes(),b'')
            self.assertEqual((out/'labels/train/plant.txt').read_text(),'1 0.0625 0.25 0.125 0.0625\n')
            self.assertEqual(sum(report['placement']['train']),1)
            self.assertEqual(report['ray_matches_extra_missed']['15'],[2,0,0])
            self.assertEqual(set(report['templates']),{'neutral_plant'})
            self.assertEqual(report['validation'],[])
            self.assertEqual(report['source_bullet_messages']['neutral_midboss'],1)
            self.assertEqual(report['pairs_by_class'],{'neutral_plant':1})

    def test_combat_pair(self):
        shot=dict(team=4,hero=dict(id=1,serial=5),unit=dict(id=2,serial=6),
                  tick=100,net=150,hero_attacks=True,bullet=True)
        shot['class']='neutral_plant'
        reply=dict(shot,tick=130,net=180,hero_attacks=False,bullet=False)
        self.assertEqual(len(list(encounters([(7,shot),(7,reply),(7,reply)]))),1)
        for override in [dict(tick=229,net=279),dict(net=182),dict(hero_attacks=True),
                         dict(unit=dict(id=2,serial=7)),dict(hero=dict(id=1,serial=6))]:
            self.assertFalse(list(encounters([(7,shot),(7,dict(reply,**override))])))
        self.assertFalse(list(encounters([(7,shot),(8,reply)])))
        self.assertFalse(list(encounters([(7,dict(shot,bullet=False)),(7,reply)])))

    def test_template(self):
        p=dict(x=10,y=10,depth_m=5)
        template=relatives(p,[0,0,20,20])
        self.assertEqual(predict(p,template,100,100),[0,0,20,20])
        self.assertEqual(predict(dict(p,depth_m=10),template,100,100),[5,5,15,15])
        self.assertEqual(iou([0,0,20,20],[5,5,15,15]),0.25)

if __name__=="__main__":
    unittest.main()
