namespace Microsoft.CodeAnalysis.SQLite.v2
{
    internal partial class SQLitePersistentStorage
    {
        private abstract class Accessor<TKey, TDatabaseKey>
            where TDatabaseKey : struct
        {
            private string _insert_or_replace_into_writecache_table_values_0primarykey_1checksum_2data;

            public Accessor()
            {
                _insert_or_replace_into_writecache_table_values_0primarykey_1checksum_2data = $"""
                        insert or replace into {0}.{1}
                        ({2})
                    """;

                return;

                string GetSelectRowIdQuery(string database)
                    => $"""
                            select rowid from {0}.{1} where
                            {2}
                            limit 1
                        """;
            }
        }
    }
}