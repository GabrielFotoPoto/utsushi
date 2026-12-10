# Méthode de travail

Rappel en quelques lignes ; la méthode s'applique à chaque lot.

1. **Cadrer** : chaque lot a une intention, un **Hors périmètre**, des **Critères** au format GIVEN / WHEN / THEN (au moins un cas d'erreur ou de droits) et les **Alternatives écartées** en une ligne chacune. Chaque critère devient un test.
2. **Maquette d'abord** : tout ce qui se voit (interface) est maquetté et validé avant d'être codé.
3. **Petits lots testés** : un lot produit un résultat observable, construit, testé et exécuté pour de vrai avant d'être validé. Tout travail qui dépasse le cadrage est signalé, pas absorbé.
4. **Pull requests relues** : une branche par sujet (`type/sujet`), une PR petite, relue par une autre personne ou un autre agent, fusion en squash. Description dans l'ordre : Intention, Hors périmètre, Critères, Vérifié, Non vérifié, puis diff.
5. **Security by design** : avant de coder, qui peut appeler la fonction, avec quelles données, que se passe-t-il si elle est détournée ? Refus par défaut, entrées validées, moindre privilège, dépendances auditées.
6. **Privacy by design** : minimiser les données, aucune donnée personnelle dans les journaux, les URL ni les tests ; cinq questions avant tout nouveau traitement (quelle donnée, pourquoi, qui la voit, combien de temps, comment l'effacer).
7. **Branche principale protégée** : pas de poussée directe sur `main`, tout passe par une PR.
8. **Documenter avec le code** : README, CHANGELOG ; dire franchement ce qui n'est pas vérifié.
